use crate::{
    contract::{
        BlendModeValue, CliRequest, CliResponse, InspectResult, LayerItem, LayerKindValue,
        OpacityValue, Operation, ThumbnailResult, ToolResult, DEFAULT_LAYER_LIMIT,
        MAX_JSON_SAFE_INTEGER, is_json_safe_i64, is_json_safe_u64,
    },
    error::CspError,
    safety::ValidatedInput,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use clipfile::{ClipFile, Database, Limits};
use rusqlite::{
    types::ValueRef,
    Connection, OptionalExtension, Row,
};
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

#[cfg(test)]
thread_local! {
    static DATABASE_PAGE_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_database_page_rows() {
    DATABASE_PAGE_ROWS.with(|value| value.set(0));
}

#[cfg(test)]
fn database_page_rows() -> usize {
    DATABASE_PAGE_ROWS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_database_page_row() {
    DATABASE_PAGE_ROWS.with(|value| value.set(value.get().saturating_add(1)));
}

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

        for value in [
            file_size_bytes,
            container_format_version,
            summary.external_chunks(),
            summary.database_payload_size(),
        ] {
            if !is_json_safe_u64(value) {
                return Err(CspError::parser_validation_failed());
            }
        }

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
        let database = clip
            .open_database()
            .map_err(|_| CspError::parser_validation_failed())?;
        preflight_layer_model(&database, parser_limits(input))?;
        flatten_layers_page_from_database(&database, cursor, limit)
    }

    fn get_thumbnail(&self, input: &ValidatedInput) -> Result<ThumbnailResult, CspError> {
        let mut clip = open_clip(input)?;
        clip.validate()
            .map_err(|_| CspError::parser_validation_failed())?;
        let database = clip
            .open_database()
            .map_err(|_| CspError::parser_validation_failed())?;
        preflight_layer_model(&database, parser_limits(input))?;
        let canvas_id = thumbnail_canvas_id(&database)?;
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
    if response.validate_json_safe_integers().is_err() {
        return CliResponse::error(CspError::parser_validation_failed());
    }
    match serde_json::to_vec(&response) {
        // main.rs は println! で終端改行を 1 byte 出す。Node 側が pipe 全体を
        // max_output_bytes で検査するため、ここでも同じ byte 列を判定する。
        Ok(serialized) if serialized.len().checked_add(1).is_some_and(|size| size <= max_output_bytes) => response,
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
        .with_max_layers(MAX_LAYER_VISITS as u64)
        .with_max_layer_tree_depth(u64::from(MAX_LAYER_DEPTH))
}

/// 高水準の document loader は全 canvas/layer と全 tree を構築する。ページングでは
/// row-count preflight のあと、SQLite の優先キュー CTE で必要な preorder 行だけを読む。
///
/// CTE は「最初の canvas root」「子」「次の sibling」「次の canvas root」を一件ずつ
/// enqueue する。sort_key は次 sibling より子を優先するため、Rust 側は limit + 1 行だけを
/// materialize すれば next_cursor を決められる。Layer/MainId の結合は SQLite の等値結合
/// （必要時は transient automatic index）で行い、Canvas ごとの Layer 全走査をしない。
const LAYER_PAGE_QUERY: &str = r#"
WITH RECURSIVE
walk(
    canvas_rowid, canvas_id, layer_id, parent_id, depth,
    prefix, sibling_ordinal, sort_key,
    name, kind_raw, opacity_raw, blend_raw, folder_flags, visibility_flags,
    first_child_id, next_sibling_id
) AS (
    SELECT
        canvas.rowid, canvas.MainId, root.MainId, NULL, 0,
        '', canvas.rowid, printf('%016X', canvas.rowid),
        root.LayerName, root.LayerType, root.LayerOpacity, root.LayerComposite,
        root.LayerFolder, root.LayerVisibility,
        NULLIF(root.LayerFirstChildIndex, 0), NULLIF(root.LayerNextIndex, 0)
    FROM Canvas AS canvas
    JOIN Layer AS root
      ON root.MainId = canvas.CanvasRootFolder AND root.CanvasId = canvas.MainId
    WHERE canvas.rowid = (SELECT MIN(rowid) FROM Canvas)

    UNION ALL

    SELECT
        walk.canvas_rowid, walk.canvas_id, child.MainId, walk.layer_id, walk.depth + 1,
        walk.sort_key || '/', 0, walk.sort_key || '/0000000000000000',
        child.LayerName, child.LayerType, child.LayerOpacity, child.LayerComposite,
        child.LayerFolder, child.LayerVisibility,
        NULLIF(child.LayerFirstChildIndex, 0), NULLIF(child.LayerNextIndex, 0)
    FROM walk
    JOIN Layer AS child
      ON child.MainId = walk.first_child_id AND child.CanvasId = walk.canvas_id
    WHERE walk.first_child_id IS NOT NULL

    UNION ALL

    SELECT
        walk.canvas_rowid, walk.canvas_id, sibling.MainId, walk.parent_id, walk.depth,
        walk.prefix, walk.sibling_ordinal + 1,
        walk.prefix || printf('%016X', walk.sibling_ordinal + 1),
        sibling.LayerName, sibling.LayerType, sibling.LayerOpacity, sibling.LayerComposite,
        sibling.LayerFolder, sibling.LayerVisibility,
        NULLIF(sibling.LayerFirstChildIndex, 0), NULLIF(sibling.LayerNextIndex, 0)
    FROM walk
    JOIN Layer AS sibling
      ON sibling.MainId = walk.next_sibling_id AND sibling.CanvasId = walk.canvas_id
    WHERE walk.parent_id IS NOT NULL AND walk.next_sibling_id IS NOT NULL

    UNION ALL

    SELECT
        next_canvas.rowid, next_canvas.MainId, next_root.MainId, NULL, 0,
        '', next_canvas.rowid, printf('%016X', next_canvas.rowid),
        next_root.LayerName, next_root.LayerType, next_root.LayerOpacity, next_root.LayerComposite,
        next_root.LayerFolder, next_root.LayerVisibility,
        NULLIF(next_root.LayerFirstChildIndex, 0), NULLIF(next_root.LayerNextIndex, 0)
    FROM walk
    JOIN Canvas AS next_canvas
      ON next_canvas.rowid = (
          SELECT candidate.rowid
          FROM Canvas AS candidate
          WHERE candidate.rowid > walk.canvas_rowid
          ORDER BY candidate.rowid
          LIMIT 1
      )
    JOIN Layer AS next_root
      ON next_root.MainId = next_canvas.CanvasRootFolder
     AND next_root.CanvasId = next_canvas.MainId
    WHERE walk.parent_id IS NULL

    ORDER BY 8
)
SELECT
    canvas_id, layer_id, parent_id, depth,
    name, kind_raw, opacity_raw, blend_raw, folder_flags, visibility_flags,
    (
        WITH RECURSIVE sibling_chain(layer_id, count) AS (
            SELECT walk.first_child_id, 1
            WHERE walk.first_child_id IS NOT NULL

            UNION ALL

            SELECT NULLIF(child.LayerNextIndex, 0), sibling_chain.count + 1
            FROM sibling_chain
            JOIN Layer AS child
              ON child.MainId = sibling_chain.layer_id AND child.CanvasId = walk.canvas_id
            WHERE sibling_chain.layer_id IS NOT NULL
              AND child.LayerNextIndex IS NOT NULL
              AND child.LayerNextIndex <> 0
              AND sibling_chain.count < 50000
        )
        SELECT COUNT(*) FROM sibling_chain WHERE layer_id IS NOT NULL
    ) AS children_count
FROM walk
LIMIT ?1 OFFSET ?2
"#;

/// root から実際に到達する layer だけを表す集合。`UNION` で同じ node を一度だけ
/// 保持するので、破損した sibling/child cycle でも検証 CTE 自体は停止する。
/// root の `LayerNextIndex` は clipfile の旧 document model と同じく辿らない。
const REACHABLE_LAYER_CTE: &str = r#"
WITH RECURSIVE
reachable(canvas_id, layer_id, is_root) AS (
    SELECT canvas.MainId, canvas.CanvasRootFolder, 1
    FROM Canvas AS canvas

    UNION

    SELECT reachable.canvas_id, child.MainId, 0
    FROM reachable
    JOIN Layer AS parent
      ON parent.MainId = reachable.layer_id AND parent.CanvasId = reachable.canvas_id
    JOIN Layer AS child
      ON child.MainId = parent.LayerFirstChildIndex AND child.CanvasId = reachable.canvas_id
    WHERE parent.LayerFirstChildIndex IS NOT NULL AND parent.LayerFirstChildIndex <> 0

    UNION

    SELECT reachable.canvas_id, sibling.MainId, 0
    FROM reachable
    JOIN Layer AS previous_sibling
      ON previous_sibling.MainId = reachable.layer_id
     AND previous_sibling.CanvasId = reachable.canvas_id
    JOIN Layer AS sibling
      ON sibling.MainId = previous_sibling.LayerNextIndex
     AND sibling.CanvasId = reachable.canvas_id
    WHERE reachable.is_root = 0
      AND previous_sibling.LayerNextIndex IS NOT NULL
      AND previous_sibling.LayerNextIndex <> 0
)
"#;

const REACHABLE_DANGLING_REFERENCE_QUERY: &str = r#"
SELECT 1
FROM reachable
JOIN Layer AS parent
  ON parent.MainId = reachable.layer_id AND parent.CanvasId = reachable.canvas_id
LEFT JOIN Layer AS child
  ON child.MainId = parent.LayerFirstChildIndex AND child.CanvasId = reachable.canvas_id
WHERE parent.LayerFirstChildIndex IS NOT NULL
  AND parent.LayerFirstChildIndex <> 0
  AND child.MainId IS NULL

UNION ALL

SELECT 1
FROM reachable
JOIN Layer AS previous_sibling
  ON previous_sibling.MainId = reachable.layer_id
 AND previous_sibling.CanvasId = reachable.canvas_id
LEFT JOIN Layer AS sibling
  ON sibling.MainId = previous_sibling.LayerNextIndex
 AND sibling.CanvasId = reachable.canvas_id
WHERE reachable.is_root = 0
  AND previous_sibling.LayerNextIndex IS NOT NULL
  AND previous_sibling.LayerNextIndex <> 0
  AND sibling.MainId IS NULL
LIMIT 1
"#;

const REACHABLE_DUPLICATE_INCOMING_QUERY: &str = r#"
, incoming(canvas_id, layer_id) AS (
    SELECT canvas.MainId, canvas.CanvasRootFolder
    FROM Canvas AS canvas

    UNION ALL

    SELECT parent.CanvasId, parent.LayerFirstChildIndex
    FROM reachable
    JOIN Layer AS parent
      ON parent.MainId = reachable.layer_id AND parent.CanvasId = reachable.canvas_id
    WHERE parent.LayerFirstChildIndex IS NOT NULL AND parent.LayerFirstChildIndex <> 0

    UNION ALL

    SELECT previous_sibling.CanvasId, previous_sibling.LayerNextIndex
    FROM reachable
    JOIN Layer AS previous_sibling
      ON previous_sibling.MainId = reachable.layer_id
     AND previous_sibling.CanvasId = reachable.canvas_id
    WHERE reachable.is_root = 0
      AND previous_sibling.LayerNextIndex IS NOT NULL
      AND previous_sibling.LayerNextIndex <> 0
)
SELECT 1
FROM incoming
JOIN (
    SELECT DISTINCT canvas_id, layer_id
    FROM reachable
) AS target
  ON target.canvas_id = incoming.canvas_id AND target.layer_id = incoming.layer_id
GROUP BY incoming.canvas_id, incoming.layer_id
HAVING COUNT(*) > 1
LIMIT 1
"#;

/// depth 上限は pagination の現在ページだけでなく、同じ document 全体に適用する。
/// この CTE は item/tree を Rust に構築せず、1 canvas の preorder を終えてから次の
/// canvas root を enqueue するため、保持する SQLite queue も深さと sibling frontier に閉じる。
const LAYER_DEPTH_CHECK_QUERY: &str = r#"
WITH RECURSIVE
walk(canvas_rowid, canvas_id, layer_id, parent_id, depth, prefix, sibling_ordinal, sort_key, first_child_id, next_sibling_id) AS (
    SELECT
        canvas.rowid, canvas.MainId, root.MainId, NULL, 0,
        '', canvas.rowid, printf('%016X', canvas.rowid),
        NULLIF(root.LayerFirstChildIndex, 0), NULLIF(root.LayerNextIndex, 0)
    FROM Canvas AS canvas
    JOIN Layer AS root
      ON root.MainId = canvas.CanvasRootFolder AND root.CanvasId = canvas.MainId
    WHERE canvas.rowid = (SELECT MIN(rowid) FROM Canvas)

    UNION ALL

    SELECT
        walk.canvas_rowid, walk.canvas_id, child.MainId, walk.layer_id, walk.depth + 1,
        walk.sort_key || '/', 0, walk.sort_key || '/0000000000000000',
        NULLIF(child.LayerFirstChildIndex, 0), NULLIF(child.LayerNextIndex, 0)
    FROM walk
    JOIN Layer AS child
      ON child.MainId = walk.first_child_id AND child.CanvasId = walk.canvas_id
    WHERE walk.first_child_id IS NOT NULL AND walk.depth <= ?1

    UNION ALL

    SELECT
        walk.canvas_rowid, walk.canvas_id, sibling.MainId, walk.parent_id, walk.depth,
        walk.prefix, walk.sibling_ordinal + 1,
        walk.prefix || printf('%016X', walk.sibling_ordinal + 1),
        NULLIF(sibling.LayerFirstChildIndex, 0), NULLIF(sibling.LayerNextIndex, 0)
    FROM walk
    JOIN Layer AS sibling
      ON sibling.MainId = walk.next_sibling_id AND sibling.CanvasId = walk.canvas_id
    WHERE walk.parent_id IS NOT NULL AND walk.next_sibling_id IS NOT NULL AND walk.depth <= ?1

    UNION ALL

    SELECT
        next_canvas.rowid, next_canvas.MainId, next_root.MainId, NULL, 0,
        '', next_canvas.rowid, printf('%016X', next_canvas.rowid),
        NULLIF(next_root.LayerFirstChildIndex, 0), NULLIF(next_root.LayerNextIndex, 0)
    FROM walk
    JOIN Canvas AS next_canvas
      ON next_canvas.rowid = (
          SELECT candidate.rowid
          FROM Canvas AS candidate
          WHERE candidate.rowid > walk.canvas_rowid
          ORDER BY candidate.rowid
          LIMIT 1
      )
    JOIN Layer AS next_root
      ON next_root.MainId = next_canvas.CanvasRootFolder
     AND next_root.CanvasId = next_canvas.MainId
    WHERE walk.parent_id IS NULL

    ORDER BY 8
)
SELECT 1 FROM walk WHERE depth > ?1 LIMIT 1
"#;

fn preflight_layer_model(database: &Database, limits: Limits) -> Result<(), CspError> {
    database
        .quick_check()
        .map_err(|_| CspError::parser_validation_failed())?;
    require_layer_model_schema(database)?;
    validate_unshadowed_model_rowid_aliases(database.connection())?;

    let canvas_count = usize::try_from(
        database
            .row_count("Canvas")
            .map_err(|_| CspError::parser_validation_failed())?,
    )
    .map_err(|_| CspError::layer_limit_exceeded())?;
    let layer_count = usize::try_from(
        database
            .row_count("Layer")
            .map_err(|_| CspError::parser_validation_failed())?,
    )
    .map_err(|_| CspError::layer_limit_exceeded())?;
    // Document を構築する前に、root と Layer 行が同じ global budget を消費する。
    ensure_model_layer_visit_budget(canvas_count, layer_count)?;
    if u64::try_from(layer_count).ok().is_none_or(|count| count > limits.max_layers()) {
        return Err(CspError::layer_limit_exceeded());
    }

    validate_physical_model_rowids(database.connection())?;
    validate_project_row(
        database.connection(),
        has_project_name_column(database.connection())?,
    )?;
    validate_canvas_rows(database.connection(), limits)?;
    validate_layer_rows(database.connection())?;
    validate_layer_model_references(database.connection())?;
    validate_layer_tree_depth(database.connection(), limits.max_layer_tree_depth())
}

fn require_layer_model_schema(database: &Database) -> Result<(), CspError> {
    const COLUMNS: &[(&str, &str)] = &[
        ("Project", "ProjectInternalVersion"),
        ("Project", "ProjectCanvas"),
        ("Canvas", "MainId"),
        ("Canvas", "CanvasUnit"),
        ("Canvas", "CanvasWidth"),
        ("Canvas", "CanvasHeight"),
        ("Canvas", "CanvasResolution"),
        ("Canvas", "CanvasRootFolder"),
        ("Canvas", "CanvasCurrentLayer"),
        ("Layer", "MainId"),
        ("Layer", "CanvasId"),
        ("Layer", "LayerName"),
        ("Layer", "LayerType"),
        ("Layer", "LayerOpacity"),
        ("Layer", "LayerComposite"),
        ("Layer", "LayerLock"),
        ("Layer", "LayerClip"),
        ("Layer", "LayerMasking"),
        ("Layer", "LayerFolder"),
        ("Layer", "LayerVisibility"),
        ("Layer", "LayerNextIndex"),
        ("Layer", "LayerFirstChildIndex"),
        ("Layer", "LayerRenderMipmap"),
        ("Layer", "LayerLayerMaskMipmap"),
    ];
    if COLUMNS
        .iter()
        .any(|(table, column)| !database.schema().has_column(table, column))
    {
        return Err(CspError::parser_validation_failed());
    }
    Ok(())
}

/// SQLite の hidden rowid は公開ページングの物理順序境界である。明示列が rowid
/// alias をshadowすると、その後の `rowid` 参照が hidden key を指さなくなるため、
/// Canvas/Layer のいずれでも fail-close する。
fn validate_unshadowed_model_rowid_aliases(connection: &Connection) -> Result<(), CspError> {
    const HIDDEN_ROWID_ALIASES: &[&str] = &["rowid", "_rowid_", "oid"];

    for table in ["Canvas", "Layer"] {
        let mut statement = connection
            .prepare("SELECT name FROM pragma_table_xinfo(?1)")
            .map_err(|_| CspError::parser_validation_failed())?;
        let mut rows = statement
            .query([table])
            .map_err(|_| CspError::parser_validation_failed())?;
        while let Some(row) = rows
            .next()
            .map_err(|_| CspError::parser_validation_failed())?
        {
            let name: String = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
            if HIDDEN_ROWID_ALIASES
                .iter()
                .any(|alias| name.eq_ignore_ascii_case(alias))
            {
                return Err(CspError::parser_validation_failed());
            }
        }
    }
    Ok(())
}

/// page CTE は Canvas rowid を zero-padded hexadecimal sort key にする。SQLite の
/// signed rowid が負だと unsigned hexadecimal の辞書順と rowid 順が一致しないため、
/// 同じ cursor が別 preorder を指さないよう、physical rowid は CTE 実行前に検証する。
/// shadow が先に排除済みなので、ここでの rowid は hidden physical key を指す。
fn validate_physical_model_rowids(connection: &Connection) -> Result<(), CspError> {
    for query in [
        "SELECT 1 FROM Canvas WHERE rowid IS NULL OR rowid < 0 LIMIT 1",
        "SELECT 1 FROM Layer WHERE rowid IS NULL OR rowid < 0 LIMIT 1",
        "SELECT 1 FROM (SELECT rowid FROM Canvas GROUP BY rowid HAVING COUNT(*) <> 1) LIMIT 1",
        "SELECT 1 FROM (SELECT rowid FROM Layer GROUP BY rowid HAVING COUNT(*) <> 1) LIMIT 1",
    ] {
        if query_has_row(connection, query, [])? {
            return Err(CspError::parser_validation_failed());
        }
    }
    Ok(())
}

fn validate_project_row(
    connection: &Connection,
    project_name_exists: bool,
) -> Result<(), CspError> {
    let query = if project_name_exists {
        "SELECT ProjectInternalVersion, ProjectCanvas, ProjectName FROM Project LIMIT 2"
    } else {
        "SELECT ProjectInternalVersion, ProjectCanvas FROM Project LIMIT 2"
    };
    let mut statement = connection
        .prepare(query)
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query([])
        .map_err(|_| CspError::parser_validation_failed())?;
    let primary_canvas_id = {
        let row = rows
            .next()
            .map_err(|_| CspError::parser_validation_failed())?
            .ok_or_else(CspError::parser_validation_failed)?;
        let _: String = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
        let project_canvas = strict_optional_i64(row, 1)?;
        if project_name_exists {
            let _: Option<String> = strict_optional_string(row, 2)?;
        }
        project_canvas
    };
    if rows
        .next()
        .map_err(|_| CspError::parser_validation_failed())?
        .is_some()
    {
        return Err(CspError::parser_validation_failed());
    }

    if let Some(primary_canvas_id) = primary_canvas_id.filter(|id| *id != 0) {
        if !is_positive_json_safe_id(primary_canvas_id)
            || query_has_row(
                connection,
                "SELECT 1 FROM Canvas WHERE MainId = ?1 LIMIT 1",
                [primary_canvas_id],
            )? == false
        {
            return Err(CspError::parser_validation_failed());
        }
    }
    Ok(())
}

/// SQLite は列識別子を ASCII case-insensitive に解決する。上流の optional
/// `ProjectName` loader は exact name を使うため、ここでは物理 schema を直接見て
/// 大小文字違いの列も present として同じ strict string 契約へ閉じる。
fn has_project_name_column(connection: &Connection) -> Result<bool, CspError> {
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_xinfo(?1)")
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query(["Project"])
        .map_err(|_| CspError::parser_validation_failed())?;
    while let Some(row) = rows
        .next()
        .map_err(|_| CspError::parser_validation_failed())?
    {
        let name: String = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
        if name.eq_ignore_ascii_case("ProjectName") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn strict_optional_i64(row: &Row<'_>, column: usize) -> Result<Option<i64>, CspError> {
    match row
        .get_ref(column)
        .map_err(|_| CspError::parser_validation_failed())?
    {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(value) => Ok(Some(value)),
        ValueRef::Real(_) | ValueRef::Text(_) | ValueRef::Blob(_) => {
            Err(CspError::parser_validation_failed())
        }
    }
}

fn strict_optional_string(row: &Row<'_>, column: usize) -> Result<Option<String>, CspError> {
    match row
        .get_ref(column)
        .map_err(|_| CspError::parser_validation_failed())?
    {
        ValueRef::Null => Ok(None),
        ValueRef::Text(value) => std::str::from_utf8(value)
            .map(|value| Some(value.to_owned()))
            .map_err(|_| CspError::parser_validation_failed()),
        ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Blob(_) => {
            Err(CspError::parser_validation_failed())
        }
    }
}

fn validate_canvas_rows(connection: &Connection, limits: Limits) -> Result<(), CspError> {
    let mut statement = connection
        .prepare(
            "SELECT MainId, CanvasUnit, CanvasWidth, CanvasHeight, CanvasResolution, CanvasRootFolder, CanvasCurrentLayer \
             FROM Canvas ORDER BY rowid",
        )
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query([])
        .map_err(|_| CspError::parser_validation_failed())?;
    while let Some(row) = rows
        .next()
        .map_err(|_| CspError::parser_validation_failed())?
    {
        let canvas_id: i64 = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
        let unit: i64 = row.get(1).map_err(|_| CspError::parser_validation_failed())?;
        let width: f64 = row.get(2).map_err(|_| CspError::parser_validation_failed())?;
        let height: f64 = row.get(3).map_err(|_| CspError::parser_validation_failed())?;
        let resolution: f64 = row.get(4).map_err(|_| CspError::parser_validation_failed())?;
        let root_layer_id: i64 = row.get(5).map_err(|_| CspError::parser_validation_failed())?;
        let current_layer_id: Option<i64> = row.get(6).map_err(|_| CspError::parser_validation_failed())?;

        if !is_positive_json_safe_id(canvas_id)
            || !is_json_safe_i64(unit)
            || !is_positive_json_safe_id(root_layer_id)
            || !is_valid_optional_id(current_layer_id)
            || !is_valid_canvas_dimension(width, limits.max_canvas_dimension())
            || !is_valid_canvas_dimension(height, limits.max_canvas_dimension())
            || !resolution.is_finite()
            || resolution <= 0.0
        {
            return Err(CspError::parser_validation_failed());
        }
    }
    Ok(())
}

fn validate_layer_rows(connection: &Connection) -> Result<(), CspError> {
    let mut statement = connection
        .prepare(
            "SELECT MainId, CanvasId, LayerName, LayerType, LayerOpacity, LayerComposite, \
             LayerLock, LayerClip, LayerMasking, LayerFolder, LayerVisibility, LayerNextIndex, \
             LayerFirstChildIndex, LayerRenderMipmap, LayerLayerMaskMipmap FROM Layer ORDER BY rowid",
        )
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query([])
        .map_err(|_| CspError::parser_validation_failed())?;
    while let Some(row) = rows
        .next()
        .map_err(|_| CspError::parser_validation_failed())?
    {
        let layer_id: i64 = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
        let canvas_id: i64 = row.get(1).map_err(|_| CspError::parser_validation_failed())?;
        let _: Option<String> = row.get(2).map_err(|_| CspError::parser_validation_failed())?;
        let raw_values = [
            row.get::<_, i64>(3).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(4).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(5).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(6).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(7).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(8).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(9).map_err(|_| CspError::parser_validation_failed())?,
            row.get::<_, i64>(10).map_err(|_| CspError::parser_validation_failed())?,
        ];
        // FirstChild/Next は deleted/history row に残る到達不能 topology を含み得る。
        // 参照先・cycle・範囲は reachable CTE でだけ検証する一方、SQLite の型・ID
        // 範囲は全 physical row で固定し、TEXT/BLOB/REAL の暗黙変換を許可しない。
        let tree_references = [strict_optional_i64(row, 11)?, strict_optional_i64(row, 12)?];
        let non_tree_references = [
            strict_optional_i64(row, 13)?,
            strict_optional_i64(row, 14)?,
        ];
        if !is_positive_json_safe_id(layer_id)
            || !is_positive_json_safe_id(canvas_id)
            || raw_values.iter().any(|value| !is_json_safe_i64(*value))
            || !(0..=256).contains(&raw_values[1])
            || tree_references
                .iter()
                .any(|value| !is_valid_optional_id(*value))
            || non_tree_references
                .iter()
                .any(|value| !is_valid_optional_id(*value))
        {
            return Err(CspError::parser_validation_failed());
        }
    }
    Ok(())
}

fn validate_layer_model_references(connection: &Connection) -> Result<(), CspError> {
    // Canvas/Layer identity と root/current layer は document 全体の不変条件なので、
    // 到達不能な history row があっても全 physical row に対して検証する。
    const INVALID_GLOBAL_MODEL_QUERIES: &[&str] = &[
        "SELECT 1 FROM Canvas GROUP BY MainId HAVING COUNT(*) > 1 LIMIT 1",
        "SELECT 1 FROM Layer GROUP BY MainId HAVING COUNT(*) > 1 LIMIT 1",
        "SELECT 1 FROM Layer AS layer LEFT JOIN Canvas AS canvas ON canvas.MainId = layer.CanvasId WHERE canvas.MainId IS NULL LIMIT 1",
        "SELECT 1 FROM Canvas AS canvas LEFT JOIN Layer AS root ON root.MainId = canvas.CanvasRootFolder AND root.CanvasId = canvas.MainId WHERE root.MainId IS NULL LIMIT 1",
        "SELECT 1 FROM Canvas AS canvas LEFT JOIN Layer AS current_layer ON current_layer.MainId = canvas.CanvasCurrentLayer AND current_layer.CanvasId = canvas.MainId WHERE canvas.CanvasCurrentLayer IS NOT NULL AND canvas.CanvasCurrentLayer <> 0 AND current_layer.MainId IS NULL LIMIT 1",
    ];
    for query in INVALID_GLOBAL_MODEL_QUERIES {
        if query_has_row(connection, query, [])? {
            return Err(CspError::parser_validation_failed());
        }
    }

    // clipfile の Document は root から到達しない deleted/history Layer を保持する。
    // その row の dangling link や cycle は公開 tree に入らないため、ここでは失敗にせず
    // root から到達する部分木だけの参照整合性を fail-close する。
    let dangling_query = format!("{REACHABLE_LAYER_CTE}{REACHABLE_DANGLING_REFERENCE_QUERY}");
    if query_has_row(connection, &dangling_query, [])? {
        return Err(CspError::parser_validation_failed());
    }
    let duplicate_query = format!("{REACHABLE_LAYER_CTE}{REACHABLE_DUPLICATE_INCOMING_QUERY}");
    if query_has_row(connection, &duplicate_query, [])? {
        return Err(CspError::parser_validation_failed());
    }
    Ok(())
}

fn validate_layer_tree_depth(connection: &Connection, maximum_depth: u64) -> Result<(), CspError> {
    let maximum_depth = i64::try_from(maximum_depth)
        .map_err(|_| CspError::layer_depth_exceeded())?;
    if query_has_row(
        connection,
        LAYER_DEPTH_CHECK_QUERY,
        [maximum_depth],
    )? {
        return Err(CspError::layer_depth_exceeded());
    }
    Ok(())
}

fn thumbnail_canvas_id(database: &Database) -> Result<i64, CspError> {
    let primary_canvas_id = database
        .connection()
        .query_row(
            "SELECT ProjectCanvas FROM Project LIMIT 1",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map_err(|_| CspError::parser_validation_failed())?
        .flatten()
        .filter(|id| *id != 0);
    if let Some(canvas_id) = primary_canvas_id {
        return Ok(canvas_id);
    }
    database
        .connection()
        .query_row("SELECT MainId FROM Canvas ORDER BY rowid LIMIT 1", [], |row| row.get(0))
        .optional()
        .map_err(|_| CspError::parser_validation_failed())?
        .ok_or_else(CspError::no_canvas)
}

fn query_has_row<P>(connection: &Connection, query: &str, parameters: P) -> Result<bool, CspError>
where
    P: rusqlite::Params,
{
    connection
        .query_row(query, parameters, |_| Ok(()))
        .optional()
        .map(|value| value.is_some())
        .map_err(|_| CspError::parser_validation_failed())
}

fn is_positive_json_safe_id(value: i64) -> bool {
    value > 0 && is_json_safe_i64(value)
}

fn is_valid_optional_id(value: Option<i64>) -> bool {
    value.is_none_or(|value| value == 0 || is_positive_json_safe_id(value))
}

fn is_valid_canvas_dimension(value: f64, limit: u32) -> bool {
    value.is_finite() && value > 0.0 && value <= f64::from(limit)
}

fn flatten_layers_page_from_database(
    database: &Database,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
    if limit == 0 {
        return Err(CspError::invalid_request());
    }
    let offset = cursor.map_or(Ok(0), parse_cursor)?;
    if offset > MAX_LAYER_VISITS {
        return Err(CspError::invalid_cursor());
    }
    let query_limit = limit
        .checked_add(1)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(CspError::layer_limit_exceeded)?;
    let query_offset = i64::try_from(offset).map_err(|_| CspError::invalid_cursor())?;
    let mut statement = database
        .connection()
        .prepare(LAYER_PAGE_QUERY)
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query([query_limit, query_offset])
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut items = Vec::with_capacity(limit);
    let mut has_next = false;

    while let Some(row) = rows
        .next()
        .map_err(|_| CspError::parser_validation_failed())?
    {
        #[cfg(test)]
        record_database_page_row();
        if items.len() == limit {
            has_next = true;
            break;
        }
        let drawing_order = u64::try_from(
            offset
                .checked_add(items.len())
                .ok_or_else(CspError::layer_limit_exceeded)?,
        )
        .map_err(|_| CspError::layer_limit_exceeded())?;
        items.push(layer_item_from_page_row(row, drawing_order)?);
    }

    // offset が末尾ちょうどなら空 page は有効だが、末尾を越える cursor は旧来の
    // walk_preorder_page と同じく fail-close する。page 用 statement を閉じてから
    // 直前 1 行だけを問い合わせるため、巨大 tree を materialize しない。
    drop(rows);
    drop(statement);
    if items.is_empty()
        && offset > 0
        && !layer_row_exists_at(
            database,
            offset
                .checked_sub(1)
                .ok_or_else(CspError::invalid_cursor)?,
        )?
    {
        return Err(CspError::invalid_cursor());
    }

    let next_cursor = if has_next {
        Some(format!(
            "offset:{}",
            offset
                .checked_add(items.len())
                .ok_or_else(CspError::layer_limit_exceeded)?
        ))
    } else {
        None
    };
    Ok((items, next_cursor))
}

fn layer_row_exists_at(database: &Database, offset: usize) -> Result<bool, CspError> {
    let query_offset = i64::try_from(offset).map_err(|_| CspError::invalid_cursor())?;
    let mut statement = database
        .connection()
        .prepare(LAYER_PAGE_QUERY)
        .map_err(|_| CspError::parser_validation_failed())?;
    let mut rows = statement
        .query([1_i64, query_offset])
        .map_err(|_| CspError::parser_validation_failed())?;
    rows.next()
        .map(|row| row.is_some())
        .map_err(|_| CspError::parser_validation_failed())
}

fn layer_item_from_page_row(row: &Row<'_>, drawing_order: u64) -> Result<LayerItem, CspError> {
    let canvas_id: i64 = row.get(0).map_err(|_| CspError::parser_validation_failed())?;
    let layer_id: i64 = row.get(1).map_err(|_| CspError::parser_validation_failed())?;
    let parent_id: Option<i64> = row.get(2).map_err(|_| CspError::parser_validation_failed())?;
    let depth: i64 = row.get(3).map_err(|_| CspError::parser_validation_failed())?;
    let name: Option<String> = row.get(4).map_err(|_| CspError::parser_validation_failed())?;
    let kind_raw: i64 = row.get(5).map_err(|_| CspError::parser_validation_failed())?;
    let opacity_raw: i64 = row.get(6).map_err(|_| CspError::parser_validation_failed())?;
    let blend_raw: i64 = row.get(7).map_err(|_| CspError::parser_validation_failed())?;
    let folder_flags: i64 = row.get(8).map_err(|_| CspError::parser_validation_failed())?;
    let visibility_flags: i64 = row.get(9).map_err(|_| CspError::parser_validation_failed())?;
    let children_count: i64 = row.get(10).map_err(|_| CspError::parser_validation_failed())?;

    if !is_positive_json_safe_id(canvas_id)
        || !is_positive_json_safe_id(layer_id)
        || !parent_id.is_none_or(is_positive_json_safe_id)
        || !is_json_safe_i64(kind_raw)
        || !is_json_safe_i64(opacity_raw)
        || !is_json_safe_i64(blend_raw)
        || !is_json_safe_i64(folder_flags)
        || !is_json_safe_i64(visibility_flags)
        || !(0..=256).contains(&opacity_raw)
    {
        return Err(CspError::parser_validation_failed());
    }
    let depth = u32::try_from(depth).map_err(|_| CspError::layer_depth_exceeded())?;
    if depth > MAX_LAYER_DEPTH {
        return Err(CspError::layer_depth_exceeded());
    }
    let children_count = usize::try_from(children_count).map_err(|_| CspError::layer_limit_exceeded())?;
    if children_count >= MAX_LAYER_VISITS || u64::try_from(children_count).ok().is_none_or(|value| value > MAX_JSON_SAFE_INTEGER) {
        return Err(CspError::layer_limit_exceeded());
    }

    Ok(LayerItem {
        // ID は JSON number ではなく文字列として公開するが、上で元の SQLite 整数を
        // safe integer 範囲に閉じてから文字列化している。
        id: layer_id.to_string(),
        parent_id: parent_id.map(|id| id.to_string()),
        canvas_id: canvas_id.to_string(),
        name,
        depth,
        drawing_order,
        kind: LayerKindValue {
            raw: kind_raw,
            classification: classify_layer_kind(kind_raw),
        },
        visible: bit_zero_is_set(visibility_flags),
        opacity: OpacityValue {
            raw: opacity_raw,
            normalized: opacity_raw as f64 / 256.0,
        },
        blend_mode: BlendModeValue {
            raw: blend_raw,
            name: known_blend_mode_name(blend_raw),
        },
        folder: bit_zero_is_set(folder_flags),
        children_count,
    })
}

fn ensure_model_layer_visit_budget(canvas_roots: usize, layer_rows: usize) -> Result<(), CspError> {
    canvas_roots
        .checked_add(layer_rows)
        .filter(|total| *total <= MAX_LAYER_VISITS)
        .map(|_| ())
        .ok_or_else(CspError::layer_limit_exceeded)
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct TraversalNode {
    canvas_id: i64,
    layer_id: i64,
    depth: u32,
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum TraversalWork {
    Node(TraversalNode),
    NextChild {
        parent: TraversalNode,
        child_index: usize,
    },
}

/// stack による preorder 走査。ページ末尾の次の 1 件だけを確認して next_cursor を確定する。
#[cfg(test)]
fn walk_preorder_page<T>(
    roots: impl IntoIterator<Item = Result<TraversalNode, CspError>>,
    offset: usize,
    limit: usize,
    mut visit: impl FnMut(&TraversalNode, u64) -> Result<T, CspError>,
    mut child_at: impl FnMut(&TraversalNode, usize) -> Result<Option<i64>, CspError>,
) -> Result<(Vec<T>, Option<String>), CspError> {
    if limit == 0 {
        return Err(CspError::invalid_request());
    }
    let mut roots = roots.into_iter();
    let mut stack = Vec::new();
    let mut visited = 0_usize;
    let mut items = Vec::with_capacity(limit);

    loop {
        let work = match stack.pop() {
            Some(work) => work,
            None => match roots.next() {
                Some(Ok(root)) => TraversalWork::Node(root),
                Some(Err(error)) => return Err(error),
                None => break,
            },
        };
        let node = match work {
            TraversalWork::Node(node) => node,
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
                    depth,
                }));
                continue;
            }
        };
        if visited >= MAX_LAYER_VISITS {
            return Err(CspError::layer_limit_exceeded());
        }
        if visited >= offset && items.len() == limit {
            let next_offset = offset
                .checked_add(items.len())
                .ok_or_else(CspError::layer_limit_exceeded)?;
            return Ok((items, Some(format!("offset:{next_offset}"))));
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

fn known_blend_mode_name(raw: i64) -> Option<&'static str> {
    match raw {
        0 => Some("normal"),
        1 => Some("darken"),
        2 => Some("multiply"),
        3 => Some("color burn"),
        4 => Some("linear burn"),
        5 => Some("subtract"),
        6 => Some("darker color"),
        7 => Some("lighten"),
        8 => Some("screen"),
        9 => Some("color dodge"),
        10 => Some("glow dodge"),
        11 => Some("add"),
        12 => Some("add glow"),
        13 => Some("lighter color"),
        14 => Some("overlay"),
        15 => Some("soft light"),
        16 => Some("hard light"),
        17 => Some("vivid light"),
        18 => Some("linear light"),
        19 => Some("pin light"),
        20 => Some("hard mix"),
        21 => Some("difference"),
        22 => Some("exclusion"),
        23 => Some("hue"),
        24 => Some("saturation"),
        25 => Some("color"),
        26 => Some("brightness"),
        30 => Some("pass through"),
        36 => Some("divide"),
        _ => None,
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
        bit_zero_is_set, database_page_rows, encode_thumbnail_payload,
        ensure_model_layer_visit_budget, parser_limits, reset_database_page_rows,
        walk_preorder_page, ClipfileAdapter, Limits, ParserAdapter, TraversalNode,
        MAX_JSON_SAFE_INTEGER, MAX_LAYER_DEPTH, MAX_LAYER_VISITS,
    };
    use crate::{
        contract::{CliRequest, CliResponse, Operation, RequestLimits},
        safety::{validate_input, ValidatedInput},
    };
    use rusqlite::{Connection, params};
    use std::{
        cell::Cell,
        fs,
        path::PathBuf,
        process,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
    };

    static NEXT_REAL_ADAPTER_FIXTURE: AtomicU64 = AtomicU64::new(0);

    struct RealAdapterFixture {
        request: CliRequest,
        input: ValidatedInput,
        document: PathBuf,
        cache_root: PathBuf,
    }

    fn real_adapter_fixture(
        operation: Operation,
        max_output_bytes: usize,
        write_database: impl FnOnce(&PathBuf),
    ) -> RealAdapterFixture {
        let number = NEXT_REAL_ADAPTER_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let base = fs::canonicalize(std::env::temp_dir())
            .expect("canonical temporary directory")
            .join(format!(
                "csp-document-cli-real-adapter-{}-{number}",
                process::id()
            ));
        let allowed_root = base.join("allowed");
        fs::create_dir_all(&allowed_root).expect("synthetic allowed root");
        let database_path = base.join("synthetic.sqlite");
        write_database(&database_path);
        let database = fs::read(&database_path).expect("synthetic SQLite database");
        let document = allowed_root.join("synthetic.clip");
        fs::write(&document, synthetic_clip_container(&database)).expect("synthetic CLIP container");
        let cache_root = base.join("cache");

        let request = CliRequest {
            schema_version: "1.0".to_owned(),
            operation,
            path: document.to_string_lossy().into_owned(),
            allowed_roots: vec![allowed_root.to_string_lossy().into_owned()],
            cache_dir: (operation == Operation::GetThumbnail)
                .then(|| cache_root.to_string_lossy().into_owned()),
            limits: RequestLimits {
                max_file_bytes: 16 * 1024 * 1024,
                timeout_ms: 10_000,
                max_output_bytes,
            },
            cursor: None,
            limit: (operation == Operation::ListLayers).then_some(1),
        };
        RealAdapterFixture {
            input: validate_input(&request).expect("synthetic real-adapter request"),
            request,
            document,
            cache_root,
        }
    }

    fn real_adapter_input(canvas_count: usize, layer_count: usize) -> ValidatedInput {
        real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, canvas_count, layer_count);
        })
        .input
    }

    fn write_synthetic_layer_database(path: &PathBuf, canvas_count: usize, layer_count: usize) {
        let mut connection = Connection::open(path).expect("open synthetic SQLite database");
        connection
            .execute_batch(
                "CREATE TABLE Project (
                    ProjectInternalVersion TEXT,
                    ProjectName TEXT,
                    ProjectCanvas INTEGER
                 );
                 CREATE TABLE Canvas (
                    MainId INTEGER,
                    CanvasUnit INTEGER,
                    CanvasWidth REAL,
                    CanvasHeight REAL,
                    CanvasResolution REAL,
                    CanvasRootFolder INTEGER,
                    CanvasCurrentLayer INTEGER
                 );
                 CREATE TABLE Layer (
                    MainId INTEGER,
                    CanvasId INTEGER,
                    LayerName TEXT,
                    LayerType INTEGER,
                    LayerOpacity INTEGER,
                    LayerComposite INTEGER,
                    LayerLock INTEGER,
                    LayerClip INTEGER,
                    LayerMasking INTEGER,
                    LayerFolder INTEGER,
                    LayerVisibility INTEGER,
                    LayerNextIndex INTEGER,
                    LayerFirstChildIndex INTEGER,
                    LayerRenderMipmap INTEGER,
                    LayerLayerMaskMipmap INTEGER
                 );",
            )
            .expect("synthetic schema");
        connection
            .execute(
                "INSERT INTO Project VALUES (?1, ?2, ?3)",
                params!["1.1.0", "synthetic", 1_i64],
            )
            .expect("synthetic project");
        let transaction = connection.transaction().expect("synthetic transaction");
        for index in 0..canvas_count {
            let canvas_id = i64::try_from(index + 1).expect("canvas id");
            let root_layer_id = 1_000_000_i64
                .checked_add(i64::try_from(index.min(layer_count.saturating_sub(1))).expect("layer index"))
                .expect("root id");
            transaction
                .execute(
                    "INSERT INTO Canvas VALUES (?1, 0, 64, 64, 72, ?2, 0)",
                    params![canvas_id, root_layer_id],
                )
                .expect("synthetic canvas");
        }
        for index in 0..layer_count {
            let layer_id = 1_000_000_i64
                .checked_add(i64::try_from(index).expect("layer index"))
                .expect("layer id");
            let canvas_id = i64::try_from(index % canvas_count + 1).expect("canvas id");
            let first_child_id = (canvas_count == 1 && index + 1 < layer_count)
                .then(|| {
                    1_000_000_i64
                        .checked_add(i64::try_from(index + 1).expect("child layer index"))
                        .expect("child layer id")
                })
                .unwrap_or(0);
            transaction
                .execute(
                    "INSERT INTO Layer VALUES (?1, ?2, 'synthetic', 256, 256, 0, 0, 0, 0, 1, 1, 0, ?3, 0, 0)",
                    params![layer_id, canvas_id, first_child_id],
                )
                .expect("synthetic root layer");
        }
        transaction.commit().expect("commit synthetic database");
    }

    fn add_canvas_preview_table(connection: &Connection) {
        connection
            .execute_batch(
                "CREATE TABLE CanvasPreview (
                    MainId INTEGER,
                    CanvasId INTEGER,
                    ImageType INTEGER,
                    ImageWidth INTEGER,
                    ImageHeight INTEGER,
                    ImageData BLOB
                 );",
            )
            .expect("synthetic CanvasPreview schema");
    }

    /// PNG の完全な画像ではなく、clipfile が CanvasPreview metadata と一致を確認する
    /// 最小 IHDR prefix だけを生成する。テスト用に実画像を repository へ保存しない。
    fn synthetic_png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::from([137, 80, 78, 71, 13, 10, 26, 10]);
        bytes.extend_from_slice(&13_u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes
    }

    fn add_unreachable_dangling_cycle(connection: &Connection) {
        connection
            .execute(
                "INSERT INTO Layer VALUES (?1, 1, 'unreachable-one', 1, 256, 0, 0, 0, 0, 0, 1, ?2, ?3, 0, 0)",
                params![1_000_001_i64, 1_000_002_i64, 9_999_999_i64],
            )
            .expect("unreachable dangling layer");
        connection
            .execute(
                "INSERT INTO Layer VALUES (?1, 1, 'unreachable-two', 1, 256, 0, 0, 0, 0, 0, 1, ?2, 0, 0, 0)",
                params![1_000_002_i64, 1_000_001_i64],
            )
            .expect("unreachable cycle layer");
    }

    fn write_text_tree_reference_cycle_database(path: &PathBuf) {
        let connection = Connection::open(path).expect("open text-reference synthetic SQLite database");
        connection
            .execute_batch(
                "CREATE TABLE Project (
                    ProjectInternalVersion TEXT,
                    ProjectName TEXT,
                    ProjectCanvas INTEGER
                 );
                 CREATE TABLE Canvas (
                    MainId INTEGER,
                    CanvasUnit INTEGER,
                    CanvasWidth REAL,
                    CanvasHeight REAL,
                    CanvasResolution REAL,
                    CanvasRootFolder INTEGER,
                    CanvasCurrentLayer INTEGER
                 );
                 CREATE TABLE Layer (
                    MainId INTEGER,
                    CanvasId INTEGER,
                    LayerName TEXT,
                    LayerType INTEGER,
                    LayerOpacity INTEGER,
                    LayerComposite INTEGER,
                    LayerLock INTEGER,
                    LayerClip INTEGER,
                    LayerMasking INTEGER,
                    LayerFolder INTEGER,
                    LayerVisibility INTEGER,
                    LayerNextIndex TEXT,
                    LayerFirstChildIndex TEXT,
                    LayerRenderMipmap INTEGER,
                    LayerLayerMaskMipmap INTEGER
                 );
                 INSERT INTO Project VALUES ('1.1.0', 'synthetic', 10);
                 INSERT INTO Canvas VALUES (10, 0, 64, 64, 72, 10, 0);
                 INSERT INTO Layer VALUES (10, 10, 'root', 1, 256, 0, 0, 0, 0, 1, 1, NULL, '20', 0, 0);
                 INSERT INTO Layer VALUES (20, 10, 'child', 1, 256, 0, 0, 0, 0, 0, 1, '020', NULL, 0, 0);",
            )
            .expect("text-reference synthetic model");
    }

    fn remove_project_name_column(connection: &Connection) {
        connection
            .execute_batch(
                "ALTER TABLE Project RENAME TO ProjectWithName;
                 CREATE TABLE Project (
                    ProjectInternalVersion TEXT,
                    ProjectCanvas INTEGER
                 );
                 INSERT INTO Project (ProjectInternalVersion, ProjectCanvas)
                    SELECT ProjectInternalVersion, ProjectCanvas FROM ProjectWithName;
                 DROP TABLE ProjectWithName;",
            )
            .expect("legacy Project schema without ProjectName");
    }

    fn synthetic_clip_container(database: &[u8]) -> Vec<u8> {
        fn push_u64(bytes: &mut Vec<u8>, value: u64) {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        fn push_chunk(bytes: &mut Vec<u8>, tag: &[u8; 8], payload: &[u8]) -> u64 {
            let offset = u64::try_from(bytes.len()).expect("synthetic offset");
            bytes.extend_from_slice(tag);
            push_u64(bytes, u64::try_from(payload.len()).expect("payload length"));
            bytes.extend_from_slice(payload);
            offset
        }

        let mut bytes = Vec::from(b"CSFCHUNK".as_slice());
        push_u64(&mut bytes, 0);
        push_u64(&mut bytes, 24);
        let mut header = Vec::new();
        push_u64(&mut header, 256);
        let database_offset_position = header.len();
        push_u64(&mut header, 0);
        push_u64(&mut header, 16);
        header.extend_from_slice(&[0x42; 16]);
        assert_eq!(push_chunk(&mut bytes, b"CHNKHead", &header), 24);
        let database_offset = push_chunk(&mut bytes, b"CHNKSQLi", database);
        push_chunk(&mut bytes, b"CHNKFoot", b"");
        let file_size = u64::try_from(bytes.len()).expect("synthetic file size");
        bytes[8..16].copy_from_slice(&file_size.to_be_bytes());
        let database_field = 24 + 16 + database_offset_position;
        bytes[database_field..database_field + 8].copy_from_slice(&database_offset.to_be_bytes());
        bytes
    }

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
            std::iter::once(Ok(TraversalNode { canvas_id: 1, layer_id: 0, depth: 0 })),
            0,
            1,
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
            std::iter::once(Ok(TraversalNode { canvas_id: 1, layer_id: 0, depth: 0 })),
            0,
            500,
            |node, _| Ok(node.layer_id),
            |node, child_index| Ok((child_index == 0 && node.layer_id + 1 < total).then_some(node.layer_id + 1)),
        )
        .expect_err("deep tree must be bounded");
        assert_eq!(error.code, "LAYER_DEPTH_EXCEEDED");
    }

    #[test]
    fn generated_wide_tree_is_rejected_at_the_layer_visit_limit() {
        let error = walk_preorder_page(
            std::iter::once(Ok(TraversalNode { canvas_id: 1, layer_id: 0, depth: 0 })),
            MAX_LAYER_VISITS,
            1,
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
    fn canvas_roots_count_against_the_model_wide_visit_budget() {
        assert!(ensure_model_layer_visit_budget(25_000, 25_000).is_ok());

        let error = ensure_model_layer_visit_budget(25_001, 25_000)
            .expect_err("canvas roots and layer rows must share one total budget");
        assert_eq!(error.code, "LAYER_LIMIT_EXCEEDED");

        let error = ensure_model_layer_visit_budget(usize::MAX, 1)
            .expect_err("counter overflow must fail closed");
        assert_eq!(error.code, "LAYER_LIMIT_EXCEEDED");
    }

    #[test]
    fn huge_canvas_root_stream_stops_after_one_page_and_one_lookahead() {
        let total = MAX_LAYER_VISITS / 2;
        ensure_model_layer_visit_budget(total, total).expect("model is within the hard cap");
        let root_reads = Cell::new(0_usize);
        let roots = std::iter::from_fn(|| {
            let index = root_reads.get();
            if index == total {
                return None;
            }
            root_reads.set(index + 1);
            Some(Ok(TraversalNode {
                canvas_id: i64::try_from(index + 1).expect("canvas id fits i64"),
                layer_id: i64::try_from(index).expect("layer id fits i64"),
                depth: 0,
            }))
        });

        let (page, next) = walk_preorder_page(
            roots,
            0,
            1,
            |node, _| Ok(node.layer_id),
            |_node, _child_index| Ok(None),
        )
        .expect("first page");

        assert_eq!(page, vec![0]);
        assert_eq!(next.as_deref(), Some("offset:1"));
        assert_eq!(root_reads.get(), 2, "the remaining canvas roots must not be scanned or retained");
    }

    #[test]
    fn real_adapter_pages_a_50k_row_valid_document_without_constructing_all_layer_items() {
        let input = real_adapter_input(25_000, 25_000);
        let limits = parser_limits(&input);
        assert_eq!(limits.max_layers(), 50_000);
        assert_eq!(limits.max_layer_tree_depth(), u64::from(MAX_LAYER_DEPTH));

        reset_database_page_rows();
        let (items, next_cursor) = ClipfileAdapter
            .list_layers(&input, None, 1)
            .expect("50,000 root-plus-layer rows are within the global model budget");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "1000000");
        assert_eq!(next_cursor.as_deref(), Some("offset:1"));
        assert_eq!(
            database_page_rows(),
            2,
            "real adapter must read only the first item and one lookahead row, never the remaining model",
        );
    }

    #[test]
    fn real_adapter_rejects_model_rows_over_the_global_budget_before_paging() {
        let input = real_adapter_input(25_001, 25_000);
        let error = ClipfileAdapter
            .list_layers(&input, None, 1)
            .expect_err("50,001 root-plus-layer rows must fail before any page is built");
        assert_eq!(error.code, "LAYER_LIMIT_EXCEEDED");
    }

    #[test]
    fn real_adapter_rejects_negative_canvas_and_layer_rowids_before_paging() {
        for table in ["Canvas", "Layer"] {
            let fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
                write_synthetic_layer_database(database_path, 1, 1);
                let connection = Connection::open(database_path).expect("open synthetic database");
                connection
                    .execute(&format!("UPDATE {table} SET rowid = -1"), [])
                    .expect("negative synthetic rowid");
            });
            let error = ClipfileAdapter
                .list_layers(&fixture.input, None, 1)
                .expect_err("negative physical rowid must not enter the sort-key CTE");
            assert_eq!(error.code, "PARSER_VALIDATION_FAILED", "{table} rowid");
        }

        let zero_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute("UPDATE Canvas SET rowid = 0", [])
                .expect("zero Canvas rowid");
            connection
                .execute("UPDATE Layer SET rowid = 0", [])
                .expect("zero Layer rowid");
        });
        assert!(
            ClipfileAdapter
                .list_layers(&zero_fixture.input, None, 1)
                .is_ok(),
            "zero is nonnegative and keeps the padded sort key unambiguous",
        );
    }

    #[test]
    fn real_adapter_rejects_explicit_rowid_aliases_before_using_hidden_physical_keys() {
        for (table, alias, mutation, main_id) in [
            ("Canvas", "RoWiD", "null", 1_i64),
            ("Canvas", "_RoWiD_", "duplicate", 1_i64),
            ("Canvas", "OID", "negative_hidden", 1_i64),
            ("Layer", "RoWiD", "null", 1_000_000_i64),
            ("Layer", "_RoWiD_", "duplicate", 1_000_000_i64),
            ("Layer", "OID", "negative_hidden", 1_000_000_i64),
        ] {
            let fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
                write_synthetic_layer_database(database_path, 2, 2);
                let connection = Connection::open(database_path).expect("open synthetic database");
                connection
                    .execute(
                        &format!("ALTER TABLE {table} ADD COLUMN \"{alias}\" INTEGER"),
                        [],
                    )
                    .expect("add explicit rowid-shadowing column");
                match mutation {
                    "null" => connection
                        .execute(&format!("UPDATE {table} SET \"{alias}\" = NULL"), [])
                        .expect("null explicit rowid alias"),
                    "duplicate" => connection
                        .execute(&format!("UPDATE {table} SET \"{alias}\" = 7"), [])
                        .expect("duplicate explicit rowid alias"),
                    "negative_hidden" => connection
                        .execute(
                            &format!("UPDATE {table} SET rowid = -1 WHERE MainId = ?1"),
                            [main_id],
                        )
                        .expect("negative hidden rowid"),
                    _ => unreachable!("fixed rowid alias fixture mutation"),
                };
            });
            let error = ClipfileAdapter
                .list_layers(&fixture.input, None, 1)
                .expect_err("explicit rowid aliases must never select a shadowed physical key");
            assert_eq!(
                error.code, "PARSER_VALIDATION_FAILED",
                "{table}.{alias} ({mutation})"
            );
        }
    }

    #[test]
    fn real_adapter_rejects_text_tree_reference_cycle_before_timeout() {
        let fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_text_tree_reference_cycle_database(database_path);
        });
        let mut request = fixture.request;
        request.limits.timeout_ms = 1_000;

        match super::execute_request(request, Arc::new(ClipfileAdapter)) {
            CliResponse::Error(response) => assert_eq!(
                response.error.code, "PARSER_VALIDATION_FAILED",
                "TEXT '20'/'020' must fail strict decoding instead of entering the tree CTE"
            ),
            CliResponse::Success(_) => panic!("TEXT tree references must fail closed"),
        }
    }

    #[test]
    fn real_adapter_rejects_non_integer_tree_reference_storage_in_unreachable_rows() {
        for (column, expression, expected_type) in [
            ("LayerFirstChildIndex", "X'14'", "blob"),
            ("LayerNextIndex", "X'14'", "blob"),
            ("LayerFirstChildIndex", "20.5", "real"),
            ("LayerNextIndex", "20.5", "real"),
        ] {
            let fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
                write_synthetic_layer_database(database_path, 1, 1);
                let connection = Connection::open(database_path).expect("open synthetic database");
                connection
                    .execute(
                        "INSERT INTO Layer VALUES (1000001, 1, 'unreachable', 1, 256, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0)",
                        [],
                    )
                    .expect("unreachable synthetic layer");
                connection
                    .execute(
                        &format!(
                            "UPDATE Layer SET {column} = {expression} WHERE MainId = 1000001"
                        ),
                        [],
                    )
                    .expect("non-integer tree reference storage");
                let stored_type: String = connection
                    .query_row(
                        &format!(
                            "SELECT typeof({column}) FROM Layer WHERE MainId = 1000001"
                        ),
                        [],
                        |row| row.get(0),
                    )
                    .expect("stored SQLite type");
                assert_eq!(stored_type, expected_type, "synthetic storage type");
            });
            let error = ClipfileAdapter
                .list_layers(&fixture.input, None, 1)
                .expect_err("all physical rows require strict integer tree references");
            assert_eq!(error.code, "PARSER_VALIDATION_FAILED", "{column}={expression}");
        }
    }

    #[test]
    fn real_adapter_ignores_unreachable_dangling_and_cyclic_layers() {
        let list_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            add_unreachable_dangling_cycle(&connection);
        });
        let (items, next_cursor) = ClipfileAdapter
            .list_layers(&list_fixture.input, None, 10)
            .expect("unreachable history rows must not invalidate the public layer tree");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "1000000");
        assert_eq!(next_cursor, None);

        let thumbnail_fixture = real_adapter_fixture(Operation::GetThumbnail, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            add_canvas_preview_table(&connection);
            add_unreachable_dangling_cycle(&connection);
        });
        let thumbnail = ClipfileAdapter
            .get_thumbnail(&thumbnail_fixture.input)
            .expect("unreachable history rows must not invalidate thumbnail lookup");
        assert!(!thumbnail.available);
        assert!(!thumbnail_fixture.cache_root.exists());
    }

    #[test]
    fn real_adapter_accepts_optional_project_name_and_legacy_project_schema() {
        let present_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
        });
        assert!(
            ClipfileAdapter
                .list_layers(&present_fixture.input, None, 1)
                .is_ok(),
            "a UTF-8 ProjectName remains compatible with the legacy loader"
        );

        let null_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute("UPDATE Project SET ProjectName = NULL", [])
                .expect("null optional ProjectName");
        });
        assert!(
            ClipfileAdapter
                .list_layers(&null_fixture.input, None, 1)
                .is_ok(),
            "NULL ProjectName remains compatible with the legacy loader"
        );

        let absent_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            remove_project_name_column(&connection);
        });
        assert!(
            ClipfileAdapter
                .list_layers(&absent_fixture.input, None, 1)
                .is_ok(),
            "ProjectName-absent legacy schemas remain compatible"
        );
    }

    #[test]
    fn real_adapter_rejects_non_text_project_name_and_multiple_project_rows() {
        for (label, expression) in [
            ("blob", "X'FF'"),
            ("invalid_utf8_text", "CAST(X'FF' AS TEXT)"),
        ] {
            let fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
                write_synthetic_layer_database(database_path, 1, 1);
                let connection = Connection::open(database_path).expect("open synthetic database");
                connection
                    .execute(&format!("UPDATE Project SET ProjectName = {expression}"), [])
                    .expect("invalid ProjectName storage");
            });
            assert_eq!(
                ClipfileAdapter
                    .list_layers(&fixture.input, None, 1)
                    .expect_err("ProjectName must be NULL or valid UTF-8 TEXT")
                    .code,
                "PARSER_VALIDATION_FAILED",
                "{label} ProjectName"
            );
        }

        let case_variant_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute_batch(
                    "ALTER TABLE Project RENAME COLUMN ProjectName TO projectname;
                     UPDATE Project SET projectname = X'FF';",
                )
                .expect("case-variant invalid ProjectName storage");
        });
        assert_eq!(
            ClipfileAdapter
                .list_layers(&case_variant_fixture.input, None, 1)
                .expect_err("case-variant ProjectName must still be strictly decoded")
                .code,
            "PARSER_VALIDATION_FAILED"
        );

        let duplicate_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute(
                    "INSERT INTO Project VALUES ('1.1.0', 'second-project-row', 1)",
                    [],
                )
                .expect("second Project row");
        });
        assert_eq!(
            ClipfileAdapter
                .list_layers(&duplicate_fixture.input, None, 1)
                .expect_err("Project is a one-row contract")
                .code,
            "PARSER_VALIDATION_FAILED"
        );
    }

    #[test]
    fn real_adapter_get_thumbnail_reads_the_primary_canvas_and_writes_only_the_cache() {
        let secondary_preview = synthetic_png_header(1, 1);
        let primary_preview = synthetic_png_header(2, 1);
        let expected_preview = primary_preview.clone();
        let fixture = real_adapter_fixture(Operation::GetThumbnail, 1_048_576, move |database_path| {
            write_synthetic_layer_database(database_path, 2, 2);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute("UPDATE Project SET ProjectCanvas = 2", [])
                .expect("select second synthetic canvas as primary");
            add_canvas_preview_table(&connection);
            connection
                .execute(
                    "INSERT INTO CanvasPreview VALUES (?1, ?2, 1, 1, 1, ?3)",
                    params![41_i64, 1_i64, secondary_preview],
                )
                .expect("secondary synthetic preview");
            connection
                .execute(
                    "INSERT INTO CanvasPreview VALUES (?1, ?2, 1, 2, 1, ?3)",
                    params![42_i64, 2_i64, primary_preview],
                )
                .expect("primary synthetic preview");
        });
        let source_before = fs::read(&fixture.document).expect("source before thumbnail read");

        let thumbnail = ClipfileAdapter
            .get_thumbnail(&fixture.input)
            .expect("valid synthetic primary preview must be available");
        assert!(thumbnail.available);
        assert_eq!(thumbnail.source, "saved_canvas_preview");
        assert_eq!(thumbnail.bytes, Some(expected_preview.len()));
        assert_eq!(thumbnail.width, Some(2));
        assert_eq!(thumbnail.height, Some(1));
        let cache_key = thumbnail.cache_key.expect("available preview has cache key");
        let cache_file = fixture
            .cache_root
            .join("thumbnails")
            .join(format!("{cache_key}.png"));
        assert_eq!(fs::read(cache_file).expect("stored synthetic preview"), expected_preview);
        assert_eq!(
            fs::read(&fixture.document).expect("source after thumbnail read"),
            source_before,
            "the real adapter must not modify the synthetic source container",
        );
    }

    #[test]
    fn real_adapter_get_thumbnail_rejects_a_valid_preview_that_exceeds_the_output_envelope() {
        let mut oversized_preview = synthetic_png_header(1, 1);
        oversized_preview.resize(385, 0);
        let fixture = real_adapter_fixture(Operation::GetThumbnail, 1_024, move |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            add_canvas_preview_table(&connection);
            connection
                .execute(
                    "INSERT INTO CanvasPreview VALUES (?1, ?2, 1, 1, 1, ?3)",
                    params![42_i64, 1_i64, oversized_preview],
                )
                .expect("bounded synthetic preview");
        });
        let source_before = fs::read(&fixture.document).expect("source before output-limit check");

        let error = ClipfileAdapter
            .get_thumbnail(&fixture.input)
            .expect_err("base64 plus the response envelope must respect max_output_bytes");
        assert_eq!(error.code, "OUTPUT_LIMIT_EXCEEDED");
        assert!(!fixture.cache_root.exists(), "failed output envelope must not create a cache");
        assert_eq!(
            fs::read(&fixture.document).expect("source after output-limit check"),
            source_before,
        );
    }

    #[test]
    fn real_adapter_rejects_dangling_cycle_and_duplicate_edges_in_reachable_tree() {
        let dangling_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute(
                    "UPDATE Layer SET LayerFirstChildIndex = 9999999 WHERE MainId = 1000000",
                    [],
                )
                .expect("reachable dangling child");
        });
        assert_eq!(
            ClipfileAdapter
                .list_layers(&dangling_fixture.input, None, 1)
                .expect_err("reachable dangling child must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
        );

        let cycle_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute(
                    "INSERT INTO Layer VALUES (1000001, 1, 'reachable-cycle', 1, 256, 0, 0, 0, 0, 0, 1, 1000001, 0, 0, 0)",
                    [],
                )
                .expect("reachable cycle layer");
            connection
                .execute(
                    "UPDATE Layer SET LayerFirstChildIndex = 1000001 WHERE MainId = 1000000",
                    [],
                )
                .expect("link reachable cycle");
        });
        assert_eq!(
            ClipfileAdapter
                .list_layers(&cycle_fixture.input, None, 1)
                .expect_err("reachable sibling cycle must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
        );

        let duplicate_fixture = real_adapter_fixture(Operation::ListLayers, 1_048_576, |database_path| {
            write_synthetic_layer_database(database_path, 1, 1);
            let connection = Connection::open(database_path).expect("open synthetic database");
            connection
                .execute(
                    "INSERT INTO Layer VALUES (1000001, 1, 'reachable-parent', 1, 256, 0, 0, 0, 0, 0, 1, 1000002, 1000002, 0, 0)",
                    [],
                )
                .expect("reachable duplicate source");
            connection
                .execute(
                    "INSERT INTO Layer VALUES (1000002, 1, 'reachable-target', 1, 256, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0)",
                    [],
                )
                .expect("reachable duplicate target");
            connection
                .execute(
                    "UPDATE Layer SET LayerFirstChildIndex = 1000001 WHERE MainId = 1000000",
                    [],
                )
                .expect("link reachable duplicate source");
        });
        assert_eq!(
            ClipfileAdapter
                .list_layers(&duplicate_fixture.input, None, 1)
                .expect_err("a reachable node with two incoming edges must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
        );
    }

    #[test]
    fn real_adapter_accepts_only_the_exact_end_cursor() {
        let input = real_adapter_input(1, 1);
        let (items, next_cursor) = ClipfileAdapter
            .list_layers(&input, Some("offset:1"), 1)
            .expect("the cursor immediately after the final layer is valid");
        assert!(items.is_empty());
        assert_eq!(next_cursor, None);

        let error = ClipfileAdapter
            .list_layers(&input, Some("offset:2"), 1)
            .expect_err("a cursor beyond the final layer must fail closed");
        assert_eq!(error.code, "INVALID_CURSOR");
    }

    #[test]
    fn real_adapter_reads_a_synthetic_tree_in_preorder_without_a_document_model() {
        let input = real_adapter_input(1, 4);
        let (items, next_cursor) = ClipfileAdapter
            .list_layers(&input, None, 4)
            .expect("a bounded synthetic chain is a valid document model");

        assert_eq!(next_cursor, None);
        assert_eq!(
            items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            vec!["1000000", "1000001", "1000002", "1000003"],
        );
        assert_eq!(
            items.iter().map(|item| item.depth).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.parent_id.as_deref())
                .collect::<Vec<_>>(),
            vec![None, Some("1000000"), Some("1000001"), Some("1000002")],
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.children_count)
                .collect::<Vec<_>>(),
            vec![1, 1, 1, 0],
        );
    }

    #[test]
    fn real_adapter_rejects_a_validly_encoded_tree_over_the_depth_limit_before_first_page() {
        let input = real_adapter_input(1, usize::try_from(MAX_LAYER_DEPTH).expect("depth fits usize") + 2);
        let error = ClipfileAdapter
            .list_layers(&input, None, 1)
            .expect_err("a depth-257 child must fail before a limit=1 page is returned");
        assert_eq!(error.code, "LAYER_DEPTH_EXCEEDED");
    }

    #[test]
    fn parser_preflight_rejects_ids_and_raw_values_outside_the_json_safe_integer_range() {
        let connection = Connection::open_in_memory().expect("in-memory SQLite");
        connection
            .execute_batch(
                "CREATE TABLE Canvas (
                    MainId INTEGER, CanvasUnit INTEGER, CanvasWidth REAL, CanvasHeight REAL,
                    CanvasResolution REAL, CanvasRootFolder INTEGER, CanvasCurrentLayer INTEGER
                 );
                 CREATE TABLE Layer (
                    MainId INTEGER, CanvasId INTEGER, LayerName TEXT, LayerType INTEGER,
                    LayerOpacity INTEGER, LayerComposite INTEGER, LayerLock INTEGER,
                    LayerClip INTEGER, LayerMasking INTEGER, LayerFolder INTEGER,
                    LayerVisibility INTEGER, LayerNextIndex INTEGER, LayerFirstChildIndex INTEGER,
                    LayerRenderMipmap INTEGER, LayerLayerMaskMipmap INTEGER
                 );",
            )
            .expect("synthetic integer schema");
        let maximum = i64::try_from(MAX_JSON_SAFE_INTEGER).expect("safe maximum fits i64");
        connection
            .execute(
                "INSERT INTO Canvas VALUES (?1, 0, 64, 64, 72, ?1, 0)",
                params![maximum],
            )
            .expect("safe canvas");
        connection
            .execute(
                "INSERT INTO Layer VALUES (?1, ?1, 'synthetic', ?2, 256, ?3, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
                params![maximum, -maximum, maximum],
            )
            .expect("safe layer");
        let limits = Limits::default();
        assert!(super::validate_canvas_rows(&connection, limits).is_ok());
        assert!(super::validate_layer_rows(&connection).is_ok());

        connection
            .execute("UPDATE Canvas SET CanvasRootFolder = ?1", params![maximum + 1])
            .expect("unsafe canvas id");
        assert_eq!(
            super::validate_canvas_rows(&connection, limits)
                .expect_err("unsafe root ID must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
        );
        connection
            .execute("UPDATE Canvas SET CanvasRootFolder = ?1", params![maximum])
            .expect("restore safe canvas id");
        connection
            .execute("UPDATE Layer SET LayerComposite = ?1", params![maximum + 1])
            .expect("unsafe blend raw value");
        assert_eq!(
            super::validate_layer_rows(&connection)
                .expect_err("unsafe raw value must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
        );
        connection
            .execute(
                "UPDATE Layer SET LayerComposite = 0, LayerFirstChildIndex = ?1",
                params![maximum + 1],
            )
            .expect("unsafe reachable linked ID");
        assert_eq!(
            super::validate_layer_model_references(&connection)
                .expect_err("unsafe reachable linked ID must fail closed")
                .code,
            "PARSER_VALIDATION_FAILED",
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
