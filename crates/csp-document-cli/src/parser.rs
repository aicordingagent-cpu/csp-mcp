use crate::{
    contract::{
        BlendModeValue, CliRequest, CliResponse, InspectResult, LayerItem, LayerKindValue,
        OpacityValue, Operation, ThumbnailResult, ToolResult, DEFAULT_LAYER_LIMIT,
    },
    error::CspError,
    safety::ValidatedInput,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use clipfile::{ClipFile, Document, Limits};
use std::{
    fs::File,
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

const MAX_LAYER_VISITS: usize = 50_000;
const MAX_LAYER_DEPTH: u32 = 256;
// JSON response と MCP content wrapper の固定部分を保守的に予約する。
const THUMBNAIL_RESPONSE_RESERVED_BYTES: usize = 512;

pub trait ParserAdapter: Send + Sync + 'static {
    fn inspect(&self, input: &ValidatedInput) -> Result<InspectResult, CspError>;
    fn list_layers(
        &self,
        input: &ValidatedInput,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<LayerItem>, Option<String>), CspError>;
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

    fn list_layers(
        &self,
        input: &ValidatedInput,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
        let mut clip = open_clip(input)?;
        clip.validate()
            .map_err(|_| CspError::parser_validation_failed())?;
        let document = clip
            .read_document()
            .map_err(|_| CspError::parser_validation_failed())?;
        flatten_layers_page(&document, cursor, limit)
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
                data_base64: None,
            });
        };
        if !preview.is_png() {
            return Err(CspError::output_limit_exceeded());
        }
        // preview は検証済み document FD から得たメモリ上の bytes だけを使う。
        // Node が cache pathname を再解決しないよう、content-addressed cache 保存前の同一 bytes を返す。
        let data_base64 = encode_thumbnail_payload(preview.data(), input.limits.max_output_bytes)?;
        let cache_key = input.store_thumbnail(preview.data())?;

        Ok(ThumbnailResult {
            available: true,
            source: "saved_canvas_preview",
            cache_key: Some(cache_key),
            mime_type: Some("image/png"),
            bytes: Some(preview.data().len()),
            width: Some(preview.width()),
            height: Some(preview.height()),
            data_base64: Some(data_base64),
        })
    }
}

fn encode_thumbnail_payload(bytes: &[u8], max_output_bytes: usize) -> Result<String, CspError> {
    let groups = bytes
        .len()
        .checked_add(2)
        .ok_or_else(CspError::output_limit_exceeded)?
        / 3;
    let encoded_length = groups
        .checked_mul(4)
        .ok_or_else(CspError::output_limit_exceeded)?;
    if encoded_length > max_output_bytes.saturating_sub(THUMBNAIL_RESPONSE_RESERVED_BYTES) {
        return Err(CspError::output_limit_exceeded());
    }
    Ok(STANDARD.encode(bytes))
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
            .list_layers(&input, cursor.as_deref(), page_limit)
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

fn flatten_layers_page(
    document: &Document,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
    let offset = cursor.map_or(Ok(0), parse_cursor)?;
    walk_preorder_page(
        offset,
        limit,
        |canvas_index| {
            let Some(canvas) = document.canvases().get(canvas_index) else {
                return Ok(None);
            };
            let tree = document
                .layer_tree(canvas.id())
                .ok_or_else(CspError::parser_validation_failed)?;
            Ok(Some(TraversalNode {
                canvas_id: canvas.id(),
                layer_id: tree.root_layer_id(),
                parent_id: None,
                depth: 0,
            }))
        },
        |canvas_index| canvas_index < document.canvases().len(),
        |node, drawing_order| {
            let tree = document
                .layer_tree(node.canvas_id)
                .ok_or_else(CspError::parser_validation_failed)?;
            let layer = document
                .layer(node.layer_id)
                .ok_or_else(CspError::parser_validation_failed)?;
            let children = tree
                .children_of(node.layer_id)
                .ok_or_else(CspError::parser_validation_failed)?;
            let raw_kind = layer.kind().raw();
            let raw_visibility = layer.visibility_flags();
            let raw_folder = layer.folder_flags();
            Ok(LayerItem {
                id: layer.id().to_string(),
                parent_id: node.parent_id.map(|id| id.to_string()),
                canvas_id: node.canvas_id.to_string(),
                name: layer.name().map(ToOwned::to_owned),
                depth: node.depth,
                drawing_order,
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
            })
        },
        |node, child_index| {
            let tree = document
                .layer_tree(node.canvas_id)
                .ok_or_else(CspError::parser_validation_failed)?;
            Ok(tree
                .children_of(node.layer_id)
                .ok_or_else(CspError::parser_validation_failed)?
                .get(child_index)
                .copied())
        },
    )
}

#[derive(Clone, Copy)]
struct TraversalNode {
    canvas_id: i64,
    layer_id: i64,
    parent_id: Option<i64>,
    depth: u32,
}

#[derive(Clone, Copy)]
enum TraversalWork {
    Node(TraversalNode),
    NextRoot {
        canvas_index: usize,
    },
    NextChild {
        parent: TraversalNode,
        child_index: usize,
    },
}

/// stack による preorder 走査。ページ末尾の次の 1 件だけを確認して next_cursor を確定する。
fn walk_preorder_page<T>(
    offset: usize,
    limit: usize,
    mut root_at: impl FnMut(usize) -> Result<Option<TraversalNode>, CspError>,
    mut has_root_at: impl FnMut(usize) -> bool,
    mut visit: impl FnMut(&TraversalNode, u64) -> Result<T, CspError>,
    mut child_at: impl FnMut(&TraversalNode, usize) -> Result<Option<i64>, CspError>,
) -> Result<(Vec<T>, Option<String>), CspError> {
    if limit == 0 {
        return Err(CspError::invalid_request());
    }
    let mut stack = vec![TraversalWork::NextRoot { canvas_index: 0 }];
    let mut visited = 0_usize;
    let mut items = Vec::with_capacity(limit);

    while let Some(work) = stack.pop() {
        // page を満たしたら、次の1件だけを確認する。root一覧や全canvasのtreeは確保しない。
        if visited >= offset && items.len() == limit {
            let has_next = match work {
                TraversalWork::Node(_) => true,
                TraversalWork::NextRoot { canvas_index } => has_root_at(canvas_index),
                TraversalWork::NextChild { parent, child_index } => child_at(&parent, child_index)?.is_some(),
            };
            if has_next {
                let next_offset = offset
                    .checked_add(items.len())
                    .ok_or_else(CspError::layer_limit_exceeded)?;
                return Ok((items, Some(format!("offset:{next_offset}"))));
            }
            continue;
        }
        let node = match work {
            TraversalWork::Node(node) => node,
            TraversalWork::NextRoot { canvas_index } => {
                let Some(root) = root_at(canvas_index)? else {
                    continue;
                };
                let next_index = canvas_index
                    .checked_add(1)
                    .ok_or_else(CspError::layer_limit_exceeded)?;
                stack.push(TraversalWork::NextRoot { canvas_index: next_index });
                stack.push(TraversalWork::Node(root));
                continue;
            }
            TraversalWork::NextChild {
                parent,
                child_index,
            } => {
                let Some(layer_id) = child_at(&parent, child_index)? else {
                    continue;
                };
                let next_index = child_index
                    .checked_add(1)
                    .ok_or_else(CspError::layer_limit_exceeded)?;
                let depth = parent
                    .depth
                    .checked_add(1)
                    .ok_or_else(CspError::layer_depth_exceeded)?;
                stack.push(TraversalWork::NextChild {
                    parent,
                    child_index: next_index,
                });
                stack.push(TraversalWork::Node(TraversalNode {
                    canvas_id: parent.canvas_id,
                    layer_id,
                    parent_id: Some(parent.layer_id),
                    depth,
                }));
                continue;
            }
        };
        if visited >= MAX_LAYER_VISITS {
            return Err(CspError::layer_limit_exceeded());
        }
        let drawing_order = u64::try_from(visited).map_err(|_| CspError::layer_limit_exceeded())?;
        let first_child = child_at(&node, 0)?;
        if node.depth >= MAX_LAYER_DEPTH && first_child.is_some() {
            return Err(CspError::layer_depth_exceeded());
        }
        let item = visit(&node, drawing_order)?;
        visited += 1;

        if visited > offset {
            items.push(item);
        }

        if first_child.is_some() {
            stack.push(TraversalWork::NextChild {
                parent: node,
                child_index: 0,
            });
        }
    }

    if offset > visited {
        return Err(CspError::invalid_cursor());
    }
    Ok((items, None))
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

fn parse_cursor(cursor: &str) -> Result<usize, CspError> {
    cursor
        .strip_prefix("offset:")
        .and_then(|offset| offset.parse::<usize>().ok())
        .ok_or_else(CspError::invalid_cursor)
}

#[cfg(test)]
mod tests {
    use super::{
        bit_zero_is_set, encode_thumbnail_payload, walk_preorder_page, TraversalNode,
        MAX_LAYER_DEPTH, MAX_LAYER_VISITS,
    };

    #[test]
    fn visibility_and_folder_use_bit_zero() {
        assert!(bit_zero_is_set(1));
        assert!(bit_zero_is_set(17));
        assert!(!bit_zero_is_set(16));
        assert!(!bit_zero_is_set(0));
    }

    #[test]
    fn layer_page_stops_after_one_lookahead_without_materializing_a_deep_tree() {
        let total = 10_000_i64;
        let (page, next) = walk_preorder_page(
            0,
            1,
            |canvas_index| {
                Ok((canvas_index == 0).then_some(TraversalNode {
                    canvas_id: 1,
                    layer_id: 0,
                    parent_id: None,
                    depth: 0,
                }))
            },
            |canvas_index| canvas_index == 0,
            |node, _| Ok(node.layer_id),
            |node, child_index| Ok((child_index == 0 && node.layer_id + 1 < total).then_some(node.layer_id + 1)),
        )
        .expect("early page");
        assert_eq!(page.len(), 1);
        assert_eq!(page[0], 0);
        assert_eq!(next.as_deref(), Some("offset:1"));
    }

    #[test]
    fn generated_deep_tree_is_rejected_without_recursive_stack_growth() {
        let total = i64::from(MAX_LAYER_DEPTH) + 2;
        let error = walk_preorder_page(
            0,
            500,
            |canvas_index| {
                Ok((canvas_index == 0).then_some(TraversalNode {
                    canvas_id: 1,
                    layer_id: 0,
                    parent_id: None,
                    depth: 0,
                }))
            },
            |canvas_index| canvas_index == 0,
            |node, _| Ok(node.layer_id),
            |node, child_index| Ok((child_index == 0 && node.layer_id + 1 < total).then_some(node.layer_id + 1)),
        )
        .expect_err("deep tree must be bounded");
        assert_eq!(error.code, "LAYER_DEPTH_EXCEEDED");
    }

    #[test]
    fn generated_wide_tree_is_rejected_at_the_layer_visit_limit() {
        let error = walk_preorder_page(
            MAX_LAYER_VISITS,
            1,
            |canvas_index| {
                Ok((canvas_index == 0).then_some(TraversalNode {
                    canvas_id: 1,
                    layer_id: 0,
                    parent_id: None,
                    depth: 0,
                }))
            },
            |canvas_index| canvas_index == 0,
            |node, _| Ok(node.layer_id),
            |node, child_index| {
                let maximum = usize::try_from(MAX_LAYER_VISITS).expect("limit fits usize");
                Ok((node.layer_id == 0 && child_index < maximum)
                    .then(|| i64::try_from(child_index + 1).expect("child fits i64")))
            },
        )
        .expect_err("wide tree must be bounded");
        assert_eq!(error.code, "LAYER_LIMIT_EXCEEDED");
    }

    #[test]
    fn limit_one_does_not_materialize_or_read_all_canvas_roots() {
        use std::{cell::Cell, rc::Rc};

        let root_reads = Rc::new(Cell::new(0_usize));
        let root_reads_for_closure = Rc::clone(&root_reads);
        let all_canvases = 100_000_usize;
        let (page, next) = walk_preorder_page(
            0,
            1,
            move |canvas_index| {
                root_reads_for_closure.set(root_reads_for_closure.get() + 1);
                Ok((canvas_index < all_canvases).then_some(TraversalNode {
                    canvas_id: i64::try_from(canvas_index).expect("canvas index fits i64"),
                    layer_id: 0,
                    parent_id: None,
                    depth: 0,
                }))
            },
            move |canvas_index| canvas_index < all_canvases,
            |node, _| Ok(node.canvas_id),
            |_node, _child_index| Ok(None),
        )
        .expect("first page");

        assert_eq!(page, vec![0]);
        assert_eq!(next.as_deref(), Some("offset:1"));
        assert_eq!(
            root_reads.get(),
            1,
            "limit=1 must not resolve layer trees for every canvas root"
        );
    }

    #[test]
    fn thumbnail_payload_reserves_json_and_mcp_envelope_before_encoding() {
        assert!(encode_thumbnail_payload(&vec![0_u8; 384], 1_024).is_ok());
        let error = encode_thumbnail_payload(&vec![0_u8; 385], 1_024)
            .expect_err("base64 payload must leave the fixed envelope budget");
        assert_eq!(error.code, "OUTPUT_LIMIT_EXCEEDED");
    }

}
