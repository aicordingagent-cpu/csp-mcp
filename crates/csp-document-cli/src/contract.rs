use crate::error::CspError;
use serde::{de, Deserialize, Deserializer, Serialize};

pub const SCHEMA_VERSION: &str = "1.0";
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// JSON を JavaScript で損失なく number として扱える最大の整数値。
pub const MAX_JSON_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// JSON を JavaScript で損失なく number として扱える最小の整数値。
pub const MIN_JSON_SAFE_INTEGER: i64 = -9_007_199_254_740_991;
pub const DEFAULT_LAYER_LIMIT: usize = 100;
pub const MAX_LAYER_LIMIT: usize = 500;
pub const MAX_REQUEST_BYTES: usize = 128 * 1024;
/// JSON Schema の maxLength と揃える Unicode code point 上限。
pub const MAX_PATH_CODE_POINTS: usize = 1_024;
pub const MAX_PATH_BYTES: usize = 4 * 1024;
/// JSON Schema の maxLength と揃える Unicode code point 上限。
pub const MAX_CURSOR_CODE_POINTS: usize = 64;
pub const MAX_CURSOR_BYTES: usize = 256;
pub const MAX_ALLOWED_ROOTS: usize = 32;

#[must_use]
pub const fn is_json_safe_u64(value: u64) -> bool {
    value <= MAX_JSON_SAFE_INTEGER
}

#[must_use]
pub const fn is_json_safe_i64(value: i64) -> bool {
    value >= MIN_JSON_SAFE_INTEGER && value <= MAX_JSON_SAFE_INTEGER as i64
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Inspect,
    ListLayers,
    GetThumbnail,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RequestLimits {
    pub max_file_bytes: u64,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CliRequest {
    pub schema_version: String,
    pub operation: Operation,
    pub path: String,
    pub allowed_roots: Vec<String>,
    pub cache_dir: Option<String>,
    pub limits: RequestLimits,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectRequestWire {
    schema_version: String,
    operation: Operation,
    path: String,
    allowed_roots: Vec<String>,
    limits: RequestLimits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListLayersRequestWire {
    schema_version: String,
    operation: Operation,
    path: String,
    allowed_roots: Vec<String>,
    limits: RequestLimits,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    cursor: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_non_null")]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetThumbnailRequestWire {
    schema_version: String,
    operation: Operation,
    path: String,
    allowed_roots: Vec<String>,
    cache_dir: String,
    limits: RequestLimits,
}

/// optional field の null は Schema 上許可しない。未指定だけを None として扱う。
fn deserialize_optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let value = Option::<T>::deserialize(deserializer)?
        .ok_or_else(|| de::Error::custom("null is not permitted"))?;
    Ok(Some(value))
}

impl<'de> Deserialize<'de> for CliRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let operation = value
            .get("operation")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| de::Error::custom("operation is required"))?;

        match operation.as_str() {
            "inspect" => {
                let request: InspectRequestWire = serde_json::from_value(value)
                    .map_err(de::Error::custom)?;
                if request.operation != Operation::Inspect {
                    return Err(de::Error::custom("operation must be inspect"));
                }
                Ok(Self {
                    schema_version: request.schema_version,
                    operation: Operation::Inspect,
                    path: request.path,
                    allowed_roots: request.allowed_roots,
                    cache_dir: None,
                    limits: request.limits,
                    cursor: None,
                    limit: None,
                })
            }
            "list_layers" => {
                let request: ListLayersRequestWire = serde_json::from_value(value)
                    .map_err(de::Error::custom)?;
                if request.operation != Operation::ListLayers {
                    return Err(de::Error::custom("operation must be list_layers"));
                }
                Ok(Self {
                    schema_version: request.schema_version,
                    operation: Operation::ListLayers,
                    path: request.path,
                    allowed_roots: request.allowed_roots,
                    cache_dir: None,
                    limits: request.limits,
                    cursor: request.cursor,
                    limit: request.limit,
                })
            }
            "get_thumbnail" => {
                let request: GetThumbnailRequestWire = serde_json::from_value(value)
                    .map_err(de::Error::custom)?;
                if request.operation != Operation::GetThumbnail {
                    return Err(de::Error::custom("operation must be get_thumbnail"));
                }
                Ok(Self {
                    schema_version: request.schema_version,
                    operation: Operation::GetThumbnail,
                    path: request.path,
                    allowed_roots: request.allowed_roots,
                    cache_dir: Some(request.cache_dir),
                    limits: request.limits,
                    cursor: None,
                    limit: None,
                })
            }
            _ => Err(de::Error::custom("operation is invalid")),
        }
    }
}

impl CliRequest {
    pub fn validate_protocol(&self) -> Result<(), CspError> {
        if self.schema_version != SCHEMA_VERSION
            || !is_bounded_protocol_string(
                &self.path,
                MAX_PATH_CODE_POINTS,
                MAX_PATH_BYTES,
            )
            || self.allowed_roots.len() > MAX_ALLOWED_ROOTS
        {
            return Err(CspError::invalid_request());
        }
        if self.allowed_roots.is_empty() {
            return Err(CspError::allowed_root_required());
        }
        if self
            .allowed_roots
            .iter()
            .any(|allowed_root| {
                !is_bounded_protocol_string(
                    allowed_root,
                    MAX_PATH_CODE_POINTS,
                    MAX_PATH_BYTES,
                )
            })
        {
            return Err(CspError::invalid_allowed_root());
        }
        if !(1_024..=8 * 1024 * 1024 * 1024).contains(&self.limits.max_file_bytes)
            || !(10..=60_000).contains(&self.limits.timeout_ms)
            || !(1_024..=MAX_OUTPUT_BYTES).contains(&self.limits.max_output_bytes)
        {
            return Err(CspError::invalid_request());
        }
        if let Some(limit) = self.limit
            && !(1..=MAX_LAYER_LIMIT).contains(&limit)
        {
            return Err(CspError::invalid_request());
        }
        if self.cursor.as_deref().is_some_and(|cursor| {
            !is_bounded_protocol_string(cursor, MAX_CURSOR_CODE_POINTS, MAX_CURSOR_BYTES)
        })
            || self
                .cache_dir
                .as_deref()
                .is_some_and(|cache_dir| {
                    !is_bounded_protocol_string(
                        cache_dir,
                        MAX_PATH_CODE_POINTS,
                        MAX_PATH_BYTES,
                    )
                })
        {
            return Err(CspError::invalid_request());
        }

        match self.operation {
            Operation::ListLayers => {
                if self.cache_dir.is_some() {
                    return Err(CspError::invalid_request());
                }
                Ok(())
            }
            Operation::GetThumbnail => {
                if self
                    .cache_dir
                    .as_deref()
                    .is_none_or(is_json_whitespace_blank)
                {
                    return Err(CspError::cache_directory_required());
                }
                if self.cursor.is_some() || self.limit.is_some() {
                    return Err(CspError::invalid_request());
                }
                Ok(())
            }
            Operation::Inspect => {
                if self.cache_dir.is_some() || self.cursor.is_some() || self.limit.is_some() {
                    return Err(CspError::invalid_request());
                }
                Ok(())
            }
        }
    }

    pub fn output_limit_or_default(&self) -> usize {
        self.limits
            .max_output_bytes
            .clamp(1_024, DEFAULT_MAX_OUTPUT_BYTES.max(MAX_OUTPUT_BYTES))
    }
}

/// JSON Schema の Unicode code point 上限と、OS 境界の UTF-8 byte 上限を両方確認する。
fn is_bounded_protocol_string(value: &str, max_code_points: usize, max_bytes: usize) -> bool {
    !is_json_whitespace_blank(value)
        && value.chars().count() <= max_code_points
        && value.len() <= max_bytes
}

/// Protocol 上の blank は JSON の ASCII whitespace だけとする。
/// U+0085 と U+FEFF は blank ではないため、path としては後段の absolute 判定に進む。
fn is_json_whitespace_blank(value: &str) -> bool {
    value
        .chars()
        .all(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
}

#[derive(Clone, Debug, Serialize)]
pub struct InspectResult {
    pub format: &'static str,
    pub file_size_bytes: u64,
    pub container_format_version: u64,
    pub external_chunk_count: u64,
    pub database_payload_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LayerKindValue {
    pub raw: i64,
    pub classification: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct OpacityValue {
    pub raw: i64,
    pub normalized: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct BlendModeValue {
    pub raw: i64,
    pub name: Option<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LayerItem {
    pub id: String,
    pub parent_id: Option<String>,
    pub canvas_id: String,
    pub name: Option<String>,
    pub depth: u32,
    pub drawing_order: u64,
    pub kind: LayerKindValue,
    pub visible: bool,
    pub opacity: OpacityValue,
    pub blend_mode: BlendModeValue,
    pub folder: bool,
    pub children_count: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ThumbnailResult {
    pub available: bool,
    pub source: &'static str,
    pub cache_key: Option<String>,
    pub mime_type: Option<&'static str>,
    pub bytes: Option<usize>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// cache を pathname で再読出ししないため、検証済み preview bytes を直接符号化する。
    pub data_base64: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum ToolResult {
    Inspect(InspectResult),
    ListLayers {
        items: Vec<LayerItem>,
        next_cursor: Option<String>,
    },
    GetThumbnail(ThumbnailResult),
}

#[derive(Clone, Debug, Serialize)]
pub struct ResponseError {
    pub code: &'static str,
    pub message: &'static str,
    pub retryable: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SuccessResponse {
    pub schema_version: &'static str,
    pub ok: bool,
    pub result: ToolResult,
}

#[derive(Clone, Debug, Serialize)]
pub struct ErrorResponse {
    pub schema_version: &'static str,
    pub ok: bool,
    pub error: ResponseError,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum CliResponse {
    Success(SuccessResponse),
    Error(ErrorResponse),
}

impl CliResponse {
    pub fn success(result: ToolResult) -> Self {
        Self::Success(SuccessResponse {
            schema_version: SCHEMA_VERSION,
            ok: true,
            result,
        })
    }

    pub fn error(error: CspError) -> Self {
        Self::Error(ErrorResponse {
            schema_version: SCHEMA_VERSION,
            ok: false,
            error: ResponseError {
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            },
        })
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Success(_))
    }

    /// 公開 JSON の数値を JavaScript safe integer 範囲へ閉じる。
    ///
    /// レイヤー ID は精度を失わない文字列契約であり、ClipfileAdapter は文字列化前に
    /// 元の整数を検査する。ここでは JSON number として公開する全 field を検査する。
    pub fn validate_json_safe_integers(&self) -> Result<(), CspError> {
        let Self::Success(success) = self else {
            return Ok(());
        };
        success.result.validate_json_safe_integers()
    }
}

impl ToolResult {
    fn validate_json_safe_integers(&self) -> Result<(), CspError> {
        match self {
            Self::Inspect(result) => {
                for value in [
                    result.file_size_bytes,
                    result.container_format_version,
                    result.external_chunk_count,
                    result.database_payload_bytes,
                ] {
                    if !is_json_safe_u64(value) {
                        return Err(CspError::parser_validation_failed());
                    }
                }
            }
            Self::ListLayers { items, .. } => {
                for item in items {
                    if !is_json_safe_u64(u64::from(item.depth))
                        || !is_json_safe_u64(item.drawing_order)
                        || !is_json_safe_usize(item.children_count)
                        || !is_json_safe_i64(item.kind.raw)
                        || !is_json_safe_i64(item.opacity.raw)
                        || !item.opacity.normalized.is_finite()
                        || !is_json_safe_i64(item.blend_mode.raw)
                    {
                        return Err(CspError::parser_validation_failed());
                    }
                }
            }
            Self::GetThumbnail(result) => {
                for value in [
                    result.bytes.map(|value| value as u128),
                    result.width.map(|value| u128::from(value)),
                    result.height.map(|value| u128::from(value)),
                ] {
                    if value.is_some_and(|value| value > u128::from(MAX_JSON_SAFE_INTEGER)) {
                        return Err(CspError::parser_validation_failed());
                    }
                }
            }
        }
        Ok(())
    }
}

fn is_json_safe_usize(value: usize) -> bool {
    u128::try_from(value)
        .map(|value| value <= u128::from(MAX_JSON_SAFE_INTEGER))
        .unwrap_or(false)
}
