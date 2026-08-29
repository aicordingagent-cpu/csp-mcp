use crate::{
    contract::{
        BlendModeValue, CliRequest, CliResponse, InspectResult, LayerItem, LayerKindValue,
        OpacityValue, Operation, ThumbnailResult, ToolResult, DEFAULT_LAYER_LIMIT,
    },
    error::CspError,
    safety::ValidatedInput,
};
use clipfile::{ClipFile, Document, LayerTree, Limits};
use std::{
    fs::File,
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

pub trait ParserAdapter: Send + Sync + 'static {
    fn inspect(&self, input: &ValidatedInput) -> Result<InspectResult, CspError>;
    fn list_layers(&self, input: &ValidatedInput) -> Result<Vec<LayerItem>, CspError>;
    fn get_thumbnail(&self, input: &ValidatedInput) -> Result<ThumbnailResult, CspError>;
}

#[derive(Default)]
pub struct ClipfileAdapter;

impl ParserAdapter for ClipfileAdapter {
    fn inspect(&self, input: &ValidatedInput) -> Result<InspectResult, CspError> {
        let file_size_bytes = input.document_size()?;
        let mut clip = open_clip(input)?;
        let container_format_version = clip.file_header().format_version();
        let summary = clip
            .validate()
            .map_err(|_| CspError::parser_validation_failed())?;

        Ok(InspectResult {
            format: "clip",
            file_size_bytes,
            container_format_version,
            external_chunk_count: summary.external_chunks(),
            database_payload_bytes: summary.database_payload_size(),
        })
    }

    fn list_layers(&self, input: &ValidatedInput) -> Result<Vec<LayerItem>, CspError> {
        let mut clip = open_clip(input)?;
        clip.validate()
            .map_err(|_| CspError::parser_validation_failed())?;
        let document = clip
            .read_document()
            .map_err(|_| CspError::parser_validation_failed())?;
        flatten_layers(&document)
    }

    fn get_thumbnail(&self, input: &ValidatedInput) -> Result<ThumbnailResult, CspError> {
        let mut clip = open_clip(input)?;
        clip.validate()
            .map_err(|_| CspError::parser_validation_failed())?;
        let document = clip
            .read_document()
            .map_err(|_| CspError::parser_validation_failed())?;
        let canvas_id = document
            .project()
            .primary_canvas_id()
            .or_else(|| document.canvases().first().map(|canvas| canvas.id()))
            .ok_or_else(CspError::no_canvas)?;

        let database = clip
            .open_database()
            .map_err(|_| CspError::parser_validation_failed())?;
        let preview = database
            .canvas_preview(canvas_id, parser_limits(input))
            .map_err(|_| CspError::parser_validation_failed())?;

        let Some(preview) = preview else {
            return Ok(ThumbnailResult {
                available: false,
                source: "saved_canvas_preview",
                cache_key: None,
                mime_type: None,
                bytes: None,
                width: None,
                height: None,
            });
        };
        if !preview.is_png() || preview.data().len() > input.limits.max_output_bytes {
            return Err(CspError::output_limit_exceeded());
        }
        let cache_key = input.store_thumbnail(preview.data())?;

        Ok(ThumbnailResult {
            available: true,
            source: "saved_canvas_preview",
            cache_key: Some(cache_key),
            mime_type: Some("image/png"),
            bytes: Some(preview.data().len()),
            width: Some(preview.width()),
            height: Some(preview.height()),
        })
    }
}

pub fn execute_request(request: CliRequest, adapter: Arc<dyn ParserAdapter>) -> CliResponse {
    let timeout_ms = request.limits.timeout_ms;
    let operation = request.operation;
    let cursor = request.cursor.clone();
    let page_limit = request.limit.unwrap_or(DEFAULT_LAYER_LIMIT);
    let input = match crate::safety::validate_input(&request) {
        Ok(input) => input,
        Err(error) => return CliResponse::error(error),
    };

    let result = run_with_timeout(timeout_ms, move || match operation {
        Operation::Inspect => adapter.inspect(&input).map(ToolResult::Inspect),
        Operation::ListLayers => adapter
            .list_layers(&input)
            .and_then(|layers| paginate_layers(layers, cursor.as_deref(), page_limit))
            .map(|(items, next_cursor)| ToolResult::ListLayers { items, next_cursor }),
        Operation::GetThumbnail => adapter
            .get_thumbnail(&input)
            .map(ToolResult::GetThumbnail),
    });

    match result {
        Ok(result) => CliResponse::success(result),
        Err(error) => CliResponse::error(error),
    }
}

pub fn response_within_output_limit(response: CliResponse, max_output_bytes: usize) -> CliResponse {
    match serde_json::to_vec(&response) {
        Ok(serialized) if serialized.len() <= max_output_bytes => response,
        _ => CliResponse::error(CspError::output_limit_exceeded()),
    }
}

fn run_with_timeout<T: Send + 'static>(
    timeout_ms: u64,
    action: impl FnOnce() -> Result<T, CspError> + Send + 'static,
) -> Result<T, CspError> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(action());
    });
    receiver
        .recv_timeout(Duration::from_millis(timeout_ms))
        .map_err(|_| CspError::parser_timeout())?
}

fn open_clip(input: &ValidatedInput) -> Result<ClipFile<File>, CspError> {
    let file = input.duplicate_document()?;
    ClipFile::open_with_limits(file, parser_limits(input))
        .map_err(|_| CspError::parser_validation_failed())
}

fn parser_limits(input: &ValidatedInput) -> Limits {
    let database_limit = input.limits.max_file_bytes.min(128 * 1024 * 1024);
    Limits::default()
        .with_max_database_size(database_limit)
        .with_max_preview_bytes(input.limits.max_output_bytes as u64)
}

fn flatten_layers(document: &Document) -> Result<Vec<LayerItem>, CspError> {
    let canvas_ids = document
        .canvases()
        .iter()
        .map(|canvas| canvas.id())
        .collect::<Vec<_>>();
    let mut items = Vec::new();
    let mut drawing_order = 0_u64;

    for canvas_id in canvas_ids {
        let tree = document
            .layer_tree(canvas_id)
            .ok_or_else(CspError::parser_validation_failed)?;
        walk_layer_tree(
            document,
            tree,
            canvas_id,
            tree.root_layer_id(),
            None,
            0,
            &mut drawing_order,
            &mut items,
        )?;
    }

    Ok(items)
}

#[allow(clippy::too_many_arguments)]
fn walk_layer_tree(
    document: &Document,
    tree: &LayerTree,
    canvas_id: i64,
    layer_id: i64,
    parent_id: Option<i64>,
    depth: u32,
    drawing_order: &mut u64,
    items: &mut Vec<LayerItem>,
) -> Result<(), CspError> {
    let layer = document
        .layer(layer_id)
        .ok_or_else(CspError::parser_validation_failed)?;
    let children = tree
        .children_of(layer_id)
        .ok_or_else(CspError::parser_validation_failed)?;
    let raw_kind = layer.kind().raw();
    let raw_visibility = layer.visibility_flags();
    let raw_folder = layer.folder_flags();
    items.push(LayerItem {
        id: layer.id().to_string(),
        parent_id: parent_id.map(|id| id.to_string()),
        canvas_id: canvas_id.to_string(),
        name: layer.name().map(ToOwned::to_owned),
        depth,
        drawing_order: *drawing_order,
        kind: LayerKindValue {
            raw: raw_kind,
            classification: classify_layer_kind(raw_kind),
        },
        // visibility/folder は CSP の flags の bit 0 だけで判定する。
        visible: bit_zero_is_set(raw_visibility),
        opacity: OpacityValue {
            raw: layer.opacity(),
            normalized: layer.opacity_fraction(),
        },
        blend_mode: BlendModeValue {
            raw: layer.blend_mode().raw(),
            name: layer.blend_mode().known_name(),
        },
        folder: bit_zero_is_set(raw_folder),
        children_count: children.len(),
    });
    *drawing_order = drawing_order
        .checked_add(1)
        .ok_or_else(CspError::parser_validation_failed)?;

    let next_depth = depth
        .checked_add(1)
        .ok_or_else(CspError::parser_validation_failed)?;
    for child_id in children {
        walk_layer_tree(
            document,
            tree,
            canvas_id,
            *child_id,
            Some(layer_id),
            next_depth,
            drawing_order,
            items,
        )?;
    }
    Ok(())
}

fn classify_layer_kind(raw: i64) -> &'static str {
    if raw & 256 != 0 {
        "root_folder"
    } else if raw & 4_096 != 0 {
        "correction"
    } else if raw & 512 != 0 {
        "camera_2d"
    } else if raw & 1 != 0 {
        "pixel"
    } else {
        "unknown"
    }
}

fn bit_zero_is_set(value: i64) -> bool {
    value & 1 != 0
}

fn paginate_layers(
    layers: Vec<LayerItem>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
    let offset = match cursor {
        None => 0,
        Some(cursor) => parse_cursor(cursor)?,
    };
    if offset > layers.len() {
        return Err(CspError::invalid_cursor());
    }
    let end = offset.saturating_add(limit).min(layers.len());
    let next_cursor = (end < layers.len()).then(|| format!("offset:{end}"));
    let page = layers
        .into_iter()
        .skip(offset)
        .take(end.saturating_sub(offset))
        .collect();
    Ok((page, next_cursor))
}

fn parse_cursor(cursor: &str) -> Result<usize, CspError> {
    cursor
        .strip_prefix("offset:")
        .and_then(|offset| offset.parse::<usize>().ok())
        .ok_or_else(CspError::invalid_cursor)
}

#[cfg(test)]
mod tests {
    use super::{bit_zero_is_set, paginate_layers};
    use crate::contract::{
        BlendModeValue, LayerItem, LayerKindValue, OpacityValue,
    };

    fn synthetic_layer(id: &str) -> LayerItem {
        LayerItem {
            id: id.to_owned(),
            parent_id: None,
            canvas_id: "synthetic-canvas".to_owned(),
            name: None,
            depth: 0,
            drawing_order: 0,
            kind: LayerKindValue {
                raw: 1,
                classification: "pixel",
            },
            visible: true,
            opacity: OpacityValue {
                raw: 256,
                normalized: 1.0,
            },
            blend_mode: BlendModeValue {
                raw: 0,
                name: Some("normal"),
            },
            folder: false,
            children_count: 0,
        }
    }

    #[test]
    fn visibility_and_folder_use_bit_zero() {
        assert!(bit_zero_is_set(1));
        assert!(bit_zero_is_set(17));
        assert!(!bit_zero_is_set(16));
        assert!(!bit_zero_is_set(0));
    }

    #[test]
    fn layer_cursor_paginates_without_exposing_paths() {
        let layers = vec![synthetic_layer("one"), synthetic_layer("two")];
        let (page, next) = paginate_layers(layers, Some("offset:1"), 1).expect("page");
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, "two");
        assert_eq!(next, None);
    }

}
