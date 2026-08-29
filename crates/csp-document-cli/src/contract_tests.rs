use crate::{
    contract::{
        BlendModeValue, CliRequest, CliResponse, InspectResult, LayerItem, LayerKindValue,
        OpacityValue, Operation, RequestLimits, ThumbnailResult, ToolResult, MAX_CURSOR_BYTES,
        MAX_PATH_BYTES,
    },
    error::CspError,
    parser::{execute_request, response_within_output_limit, ClipfileAdapter, ParserAdapter},
    safety::ValidatedInput,
};
use std::{
    fs,
    path::PathBuf,
    process,
    sync::{atomic::{AtomicU64, Ordering}, Arc},
    thread,
    time::Duration,
};

static NEXT_TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct FixtureAdapter;

#[derive(Default)]
struct ThumbnailFixtureAdapter;

#[derive(Default)]
struct SlowAdapter;

impl ParserAdapter for FixtureAdapter {
    fn inspect(&self, _input: &ValidatedInput) -> Result<InspectResult, CspError> {
        Ok(InspectResult {
            format: "clip",
            file_size_bytes: 16,
            container_format_version: 256,
            external_chunk_count: 0,
            database_payload_bytes: 0,
        })
    }

    fn list_layers(
        &self,
        _input: &ValidatedInput,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
        let layers = vec![synthetic_layer("one"), synthetic_layer("two")];
        let offset = cursor
            .map(|value| {
                value
                    .strip_prefix("offset:")
                    .and_then(|number| number.parse::<usize>().ok())
                    .ok_or_else(CspError::invalid_cursor)
            })
            .transpose()?
            .unwrap_or(0);
        if offset > layers.len() {
            return Err(CspError::invalid_cursor());
        }
        let end = offset.saturating_add(limit).min(layers.len());
        let next = (end < layers.len()).then(|| format!("offset:{end}"));
        Ok((layers.into_iter().skip(offset).take(end - offset).collect(), next))
    }

    fn get_thumbnail(&self, _input: &ValidatedInput) -> Result<ThumbnailResult, CspError> {
        Ok(ThumbnailResult {
            available: false,
            source: "saved_canvas_preview",
            cache_key: None,
            mime_type: None,
            bytes: None,
            width: None,
            height: None,
            data_base64: None,
        })
    }
}

impl ParserAdapter for ThumbnailFixtureAdapter {
    fn inspect(&self, input: &ValidatedInput) -> Result<InspectResult, CspError> {
        FixtureAdapter.inspect(input)
    }

    fn list_layers(
        &self,
        input: &ValidatedInput,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
        FixtureAdapter.list_layers(input, cursor, limit)
    }

    fn get_thumbnail(&self, _input: &ValidatedInput) -> Result<ThumbnailResult, CspError> {
        Ok(ThumbnailResult {
            available: true,
            source: "saved_canvas_preview",
            cache_key: Some("4c4b6a3be1314ab86138bef4314dde022e600960d8689a2c8f8631802d20dab6".to_owned()),
            mime_type: Some("image/png"),
            bytes: Some(8),
            width: Some(16),
            height: Some(8),
            // 実画像ではない PNG signature mock。fixture は実データを含まない。
            data_base64: Some("iVBORw0KGgo=".to_owned()),
        })
    }
}

impl ParserAdapter for SlowAdapter {
    fn inspect(&self, _input: &ValidatedInput) -> Result<InspectResult, CspError> {
        thread::sleep(Duration::from_millis(50));
        FixtureAdapter.inspect(_input)
    }

    fn list_layers(
        &self,
        input: &ValidatedInput,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<LayerItem>, Option<String>), CspError> {
        FixtureAdapter.list_layers(input, cursor, limit)
    }

    fn get_thumbnail(&self, input: &ValidatedInput) -> Result<ThumbnailResult, CspError> {
        FixtureAdapter.get_thumbnail(input)
    }
}

fn synthetic_layer(id: &str) -> LayerItem {
    LayerItem {
        id: id.to_owned(),
        parent_id: None,
        canvas_id: "synthetic-canvas".to_owned(),
        name: Some("Synthetic layer".to_owned()),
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

fn temporary_directory(name: &str) -> PathBuf {
    let number = NEXT_TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "csp-document-cli-contract-{name}-{}-{number}",
        process::id()
    ));
    fs::create_dir_all(&path).expect("temporary directory");
    path
}

fn synthetic_request(operation: Operation) -> (CliRequest, PathBuf, PathBuf) {
    let base = temporary_directory("request");
    let allowed_root = base.join("allowed");
    let cache_root = base.join("cache");
    fs::create_dir_all(&allowed_root).expect("allowed root");
    let document = allowed_root.join("synthetic.clip");
    fs::write(&document, b"CSFCHUNKsynthetic").expect("synthetic document");
    let request = CliRequest {
        schema_version: "1.0".to_owned(),
        operation,
        path: document.to_string_lossy().into_owned(),
        allowed_roots: vec![allowed_root.to_string_lossy().into_owned()],
        cache_dir: (operation == Operation::GetThumbnail)
            .then(|| cache_root.to_string_lossy().into_owned()),
        limits: RequestLimits {
            max_file_bytes: 1_048_576,
            timeout_ms: 1_000,
            max_output_bytes: 1_048_576,
        },
        cursor: None,
        limit: None,
    };
    (request, document, cache_root)
}

fn error_code(response: &CliResponse) -> Option<&'static str> {
    match response {
        CliResponse::Error(error) => Some(error.error.code),
        CliResponse::Success(_) => None,
    }
}

#[test]
fn rust_accepts_shared_request_contract_fixtures() {
    let repository_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for fixture in [
        "request-inspect.json",
        "request-list-layers.json",
        "request-get-thumbnail.json",
    ] {
        let text = fs::read_to_string(repository_root.join("contracts/fixtures").join(fixture))
            .expect("fixture");
        let request: CliRequest = serde_json::from_str(&text).expect("request contract");
        request.validate_protocol().expect("valid request shape");
    }
}

#[test]
fn rust_rejects_shared_operation_specific_request_negative_fixtures() {
    let repository_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for fixture in [
        "request-inspect-with-cache-dir-invalid.json",
        "request-inspect-with-cursor-invalid.json",
        "request-list-layers-with-cache-dir-invalid.json",
        "request-get-thumbnail-with-cursor-invalid.json",
    ] {
        let text = fs::read_to_string(repository_root.join("contracts/fixtures").join(fixture))
            .expect("fixture");
        let request: CliRequest = serde_json::from_str(&text).expect("known fields deserialize");
        assert_eq!(
            request.validate_protocol().expect_err("operation-specific field must be rejected").code,
            "INVALID_REQUEST",
            "{fixture}"
        );
    }
}

#[test]
fn rust_accepts_shared_response_contract_fixtures() {
    let repository_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for fixture in [
        "response-inspect.json",
        "response-layers.json",
        "response-thumbnail-available.json",
        "response-thumbnail-unavailable.json",
        "response-error.json",
    ] {
        let value: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(repository_root.join("contracts/fixtures").join(fixture))
                .expect("fixture"),
        )
        .expect("response JSON");
        assert_eq!(value["schema_version"], "1.0");
        assert!(value["ok"].is_boolean());
        if fixture == "response-thumbnail-available.json" {
            assert_eq!(value["result"]["operation"], "get_thumbnail");
            assert_eq!(value["result"]["available"], true);
            assert!(value["result"]["cache_key"].is_string());
            assert_eq!(value["result"]["mime_type"], "image/png");
            assert!(value["result"]["data_base64"].is_string());
        }
        if fixture == "response-thumbnail-unavailable.json" {
            assert_eq!(value["result"]["operation"], "get_thumbnail");
            assert_eq!(value["result"]["available"], false);
            assert!(value["result"]["cache_key"].is_null());
            assert!(value["result"]["mime_type"].is_null());
            assert!(value["result"]["data_base64"].is_null());
        }
    }
}

#[test]
fn mock_adapter_proves_layer_cursor_contract_without_a_real_document() {
    let (mut request, _document, _cache_root) = synthetic_request(Operation::ListLayers);
    request.cursor = Some("offset:1".to_owned());
    request.limit = Some(1);
    let response = execute_request(request, Arc::new(FixtureAdapter));
    let CliResponse::Success(success) = response else {
        panic!("fixture adapter should return a successful contract response");
    };
    let ToolResult::ListLayers { items, next_cursor } = success.result else {
        panic!("layer result expected");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "two");
    assert_eq!(next_cursor, None);
}

#[test]
fn real_adapter_never_fakes_success_for_an_incomplete_clip_container() {
    let (request, _document, _cache_root) = synthetic_request(Operation::Inspect);
    let response = execute_request(request, Arc::new(ClipfileAdapter));
    assert_eq!(error_code(&response), Some("PARSER_VALIDATION_FAILED"));
}

#[test]
fn unsupported_extension_and_magic_are_structured_errors() {
    let (mut extension_request, document, _cache_root) = synthetic_request(Operation::Inspect);
    let non_clip = document.with_extension("txt");
    fs::write(&non_clip, b"CSFCHUNKsynthetic").expect("non clip source");
    extension_request.path = non_clip.to_string_lossy().into_owned();
    assert_eq!(
        error_code(&execute_request(extension_request, Arc::new(FixtureAdapter))),
        Some("UNSUPPORTED_EXTENSION")
    );

    let (request, document, _cache_root) = synthetic_request(Operation::Inspect);
    fs::write(&document, b"not-a-clip").expect("invalid magic source");
    assert_eq!(
        error_code(&execute_request(request, Arc::new(FixtureAdapter))),
        Some("INVALID_CLIP_MAGIC")
    );
}

#[test]
fn file_size_cache_location_and_timeout_are_enforced() {
    let (mut size_request, document, _cache_root) = synthetic_request(Operation::Inspect);
    let mut oversized = b"CSFCHUNK".to_vec();
    oversized.resize(2_048, b'x');
    fs::write(&document, oversized).expect("oversized source");
    size_request.limits.max_file_bytes = 1_024;
    assert_eq!(
        error_code(&execute_request(size_request, Arc::new(FixtureAdapter))),
        Some("FILE_TOO_LARGE")
    );

    let (mut cache_request, document, _cache_root) = synthetic_request(Operation::GetThumbnail);
    cache_request.cache_dir = Some(
        document
            .parent()
            .expect("document parent")
            .join("synthetic-cache")
            .to_string_lossy()
            .into_owned(),
    );
    assert_eq!(
        error_code(&execute_request(cache_request, Arc::new(FixtureAdapter))),
        Some("CACHE_ADJACENT_TO_DOCUMENT")
    );

    let (mut timeout_request, _document, _cache_root) = synthetic_request(Operation::Inspect);
    timeout_request.limits.timeout_ms = 10;
    assert_eq!(
        error_code(&execute_request(timeout_request, Arc::new(SlowAdapter))),
        Some("PARSER_TIMEOUT")
    );
}

#[test]
fn inspection_keeps_the_source_bytes_and_does_not_create_a_cache() {
    let (request, document, cache_root) = synthetic_request(Operation::Inspect);
    let before = fs::read(&document).expect("source before");
    let response = execute_request(request, Arc::new(FixtureAdapter));
    assert!(response.is_ok());
    assert_eq!(fs::read(&document).expect("source after"), before);
    assert!(!cache_root.exists());
}

#[test]
fn unavailable_preview_does_not_create_an_empty_cache_root() {
    let (request, _document, cache_root) = synthetic_request(Operation::GetThumbnail);
    let response = execute_request(request, Arc::new(FixtureAdapter));
    assert!(response.is_ok());
    assert!(!cache_root.exists(), "cache root must remain absent until a preview is saved");
}

#[test]
fn available_preview_payload_is_returned_in_the_bounded_cli_response() {
    let (request, _document, cache_root) = synthetic_request(Operation::GetThumbnail);
    let response = execute_request(request, Arc::new(ThumbnailFixtureAdapter));
    let CliResponse::Success(success) = &response else {
        panic!("thumbnail fixture must return success");
    };
    let ToolResult::GetThumbnail(result) = &success.result else {
        panic!("thumbnail result expected");
    };
    assert_eq!(result.data_base64.as_deref(), Some("iVBORw0KGgo="));
    assert!(response_within_output_limit(response, 1_024).is_ok());
    assert!(!cache_root.exists(), "mock payload must not need a cache pathname read");
}

#[test]
fn oversized_success_response_becomes_a_structured_error() {
    let response = CliResponse::success(ToolResult::ListLayers {
        items: vec![LayerItem {
            name: Some("x".repeat(4_096)),
            ..synthetic_layer("large")
        }],
        next_cursor: None,
    });
    assert_eq!(
        error_code(&response_within_output_limit(response, 1_024)),
        Some("OUTPUT_LIMIT_EXCEEDED")
    );
}

#[test]
fn path_and_cursor_lengths_are_bounded_before_filesystem_access() {
    let (mut path_request, _document, _cache_root) = synthetic_request(Operation::Inspect);
    path_request.path = "x".repeat(MAX_PATH_BYTES + 1);
    assert_eq!(path_request.validate_protocol().unwrap_err().code, "INVALID_REQUEST");

    let (mut cursor_request, _document, _cache_root) = synthetic_request(Operation::ListLayers);
    cursor_request.cursor = Some("x".repeat(MAX_CURSOR_BYTES + 1));
    assert_eq!(cursor_request.validate_protocol().unwrap_err().code, "INVALID_REQUEST");
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_rejected_after_canonicalization() {
    use std::os::unix::fs::symlink;

    let base = temporary_directory("symlink");
    let allowed_root = base.join("allowed");
    let outside_root = base.join("outside");
    fs::create_dir_all(&allowed_root).expect("allowed root");
    fs::create_dir_all(&outside_root).expect("outside root");
    let outside_document = outside_root.join("outside.clip");
    fs::write(&outside_document, b"CSFCHUNKsynthetic").expect("outside document");
    let escaped_link = allowed_root.join("escape.clip");
    symlink(&outside_document, &escaped_link).expect("symlink");

    let request = CliRequest {
        schema_version: "1.0".to_owned(),
        operation: Operation::Inspect,
        path: escaped_link.to_string_lossy().into_owned(),
        allowed_roots: vec![allowed_root.to_string_lossy().into_owned()],
        cache_dir: None,
        limits: RequestLimits {
            max_file_bytes: 1_048_576,
            timeout_ms: 1_000,
            max_output_bytes: 1_048_576,
        },
        cursor: None,
        limit: None,
    };
    let response = execute_request(request, Arc::new(FixtureAdapter));
    assert_eq!(error_code(&response), Some("PATH_OUTSIDE_ALLOWED_ROOT"));
}
