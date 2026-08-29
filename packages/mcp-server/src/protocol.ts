import type { ServerConfig } from "./config.js";

export const SCHEMA_VERSION = "1.0" as const;

export type Operation = "inspect" | "list_layers" | "get_thumbnail";

export interface CliRequest {
  schema_version: typeof SCHEMA_VERSION;
  operation: Operation;
  path: string;
  allowed_roots: string[];
  cache_dir?: string;
  limits: { max_file_bytes: number; timeout_ms: number; max_output_bytes: number };
  cursor?: string;
  limit?: number;
}

export interface CliError { code: string; message: string; retryable: boolean }

export interface InspectResult {
  operation: "inspect";
  format: "clip";
  file_size_bytes: number;
  container_format_version: number;
  external_chunk_count: number;
  database_payload_bytes: number;
}

export interface LayerItem {
  id: string;
  parent_id: string | null;
  canvas_id: string;
  name: string | null;
  depth: number;
  drawing_order: number;
  kind: { raw: number; classification: string };
  visible: boolean;
  opacity: { raw: number; normalized: number };
  blend_mode: { raw: number; name: string | null };
  folder: boolean;
  children_count: number;
}

export interface ListLayersResult {
  operation: "list_layers";
  items: LayerItem[];
  next_cursor: string | null;
}

export interface ThumbnailAvailableResult {
  operation: "get_thumbnail";
  available: true;
  source: "saved_canvas_preview";
  cache_key: string;
  mime_type: "image/png";
  bytes: number;
  width: number;
  height: number;
  /** Rust CLI が検査済み preview bytes から直接作る canonical base64。Node は cache を再 open しない。 */
  data_base64: string;
}

export interface ThumbnailUnavailableResult {
  operation: "get_thumbnail";
  available: false;
  source: "saved_canvas_preview";
  cache_key: null;
  mime_type: null;
  bytes: null;
  width: null;
  height: null;
  data_base64: null;
}

export type ToolResult =
  | InspectResult
  | ListLayersResult
  | ThumbnailAvailableResult
  | ThumbnailUnavailableResult;

export interface CliSuccessResponse {
  schema_version: typeof SCHEMA_VERSION;
  ok: true;
  result: ToolResult;
}

export interface CliErrorResponse {
  schema_version: typeof SCHEMA_VERSION;
  ok: false;
  error: CliError;
}

export type CliResponse = CliSuccessResponse | CliErrorResponse;

export function createRequest(
  operation: Operation,
  documentPath: string,
  config: ServerConfig,
  options: { cursor?: string; limit?: number } = {},
): CliRequest {
  const request: CliRequest = {
    schema_version: SCHEMA_VERSION,
    operation,
    path: documentPath,
    allowed_roots: config.allowedRoots,
    limits: {
      max_file_bytes: config.maxFileBytes,
      timeout_ms: config.timeoutMs,
      max_output_bytes: config.maxOutputBytes,
    },
  };
  if (operation === "get_thumbnail") request.cache_dir = config.cacheDir;
  if (operation === "list_layers") {
    if (options.cursor !== undefined) request.cursor = options.cursor;
    if (options.limit !== undefined) request.limit = options.limit;
  }
  return request;
}

/**
 * stdin 境界でも operation 別の closed request schema を守る。
 * Rust 側の最終検証の前に、意図しない operation 固有 field を子プロセスへ渡さない。
 */
export function isCliRequest(value: unknown): value is CliRequest {
  if (!isRecord(value) || !hasRequestCommonFields(value)) return false;
  switch (value.operation) {
    case "inspect":
      return hasExactKeys(value, ["schema_version", "operation", "path", "allowed_roots", "limits"]);
    case "list_layers":
      return (
        hasOnlyKeys(value, ["schema_version", "operation", "path", "allowed_roots", "limits", "cursor", "limit"]) &&
        (value.cursor === undefined || (typeof value.cursor === "string" && value.cursor.length > 0 && value.cursor.length <= 256)) &&
        (value.limit === undefined || isIntegerInRange(value.limit, 1, 500))
      );
    case "get_thumbnail":
      return (
        hasExactKeys(value, ["schema_version", "operation", "path", "allowed_roots", "cache_dir", "limits"]) &&
        typeof value.cache_dir === "string" && value.cache_dir.length > 0
      );
    default:
      return false;
  }
}

function hasRequestCommonFields(value: Record<string, unknown>): boolean {
  return (
    ["schema_version", "operation", "path", "allowed_roots", "limits"].every((key) => Object.hasOwn(value, key)) &&
    value.schema_version === SCHEMA_VERSION &&
    (value.operation === "inspect" || value.operation === "list_layers" || value.operation === "get_thumbnail") &&
    typeof value.path === "string" && value.path.length > 0 && value.path.length <= 4096 &&
    Array.isArray(value.allowed_roots) && value.allowed_roots.length > 0 && value.allowed_roots.length <= 32 &&
    value.allowed_roots.every((root) => typeof root === "string" && root.length > 0 && root.length <= 4096) &&
    isRecord(value.limits) &&
    hasExactKeys(value.limits, ["max_file_bytes", "timeout_ms", "max_output_bytes"]) &&
    isIntegerInRange(value.limits.max_file_bytes, 1024, 8 * 1024 * 1024 * 1024) &&
    isIntegerInRange(value.limits.timeout_ms, 10, 60_000) &&
    isIntegerInRange(value.limits.max_output_bytes, 1024, 16 * 1024 * 1024)
  );
}

/** CLI の成功 result は operation ごとの closed schema としてのみ受理する。 */
export function parseCliResponse(stdout: Buffer, expectedOperation?: Operation): CliResponse {
  let value: unknown;
  try {
    value = JSON.parse(stdout.toString("utf8"));
  } catch {
    throw new CliProtocolError("INVALID_CLI_OUTPUT", "The parser CLI did not return one valid JSON response.");
  }
  if (!isCliResponse(value)) {
    throw new CliProtocolError("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid response contract.");
  }
  if (value.ok && expectedOperation !== undefined && value.result.operation !== expectedOperation) {
    throw new CliProtocolError("CLI_OPERATION_MISMATCH", "The parser CLI returned a result for a different operation.");
  }
  return value;
}

export class CliProtocolError extends Error {
  public constructor(public readonly code: string, message: string) {
    super(message);
  }
}

function isCliResponse(value: unknown): value is CliResponse {
  if (!isRecord(value) || value.schema_version !== SCHEMA_VERSION || typeof value.ok !== "boolean") return false;
  if (value.ok) {
    return hasExactKeys(value, ["schema_version", "ok", "result"]) && isToolResult(value.result);
  }
  return (
    hasExactKeys(value, ["schema_version", "ok", "error"]) &&
    isRecord(value.error) &&
    hasExactKeys(value.error, ["code", "message", "retryable"]) &&
    typeof value.error.code === "string" &&
    typeof value.error.message === "string" &&
    typeof value.error.retryable === "boolean"
  );
}

function isToolResult(value: unknown): value is ToolResult {
  if (!isRecord(value) || typeof value.operation !== "string") return false;
  switch (value.operation) {
    case "inspect":
      return (
        hasExactKeys(value, ["operation", "format", "file_size_bytes", "container_format_version", "external_chunk_count", "database_payload_bytes"]) &&
        value.format === "clip" &&
        isNonNegativeInteger(value.file_size_bytes) &&
        isNonNegativeInteger(value.container_format_version) &&
        isNonNegativeInteger(value.external_chunk_count) &&
        isNonNegativeInteger(value.database_payload_bytes)
      );
    case "list_layers":
      return (
        hasExactKeys(value, ["operation", "items", "next_cursor"]) &&
        Array.isArray(value.items) && value.items.every(isLayerItem) &&
        (typeof value.next_cursor === "string" || value.next_cursor === null)
      );
    case "get_thumbnail":
      return isThumbnailResult(value);
    default:
      return false;
  }
}

function isLayerItem(value: unknown): value is LayerItem {
  return (
    isRecord(value) &&
    hasExactKeys(value, ["id", "parent_id", "canvas_id", "name", "depth", "drawing_order", "kind", "visible", "opacity", "blend_mode", "folder", "children_count"]) &&
    typeof value.id === "string" &&
    (typeof value.parent_id === "string" || value.parent_id === null) &&
    typeof value.canvas_id === "string" &&
    (typeof value.name === "string" || value.name === null) &&
    isNonNegativeInteger(value.depth) &&
    isNonNegativeInteger(value.drawing_order) &&
    isRecord(value.kind) && hasExactKeys(value.kind, ["raw", "classification"]) &&
    isInteger(value.kind.raw) && typeof value.kind.classification === "string" &&
    typeof value.visible === "boolean" &&
    isRecord(value.opacity) && hasExactKeys(value.opacity, ["raw", "normalized"]) &&
    isInteger(value.opacity.raw) && isFiniteNumber(value.opacity.normalized) &&
    isRecord(value.blend_mode) && hasExactKeys(value.blend_mode, ["raw", "name"]) &&
    isInteger(value.blend_mode.raw) && (typeof value.blend_mode.name === "string" || value.blend_mode.name === null) &&
    typeof value.folder === "boolean" && isNonNegativeInteger(value.children_count)
  );
}

function isThumbnailResult(value: Record<string, unknown>): boolean {
  const keys = ["operation", "available", "source", "cache_key", "mime_type", "bytes", "width", "height", "data_base64"];
  if (!hasExactKeys(value, keys) || typeof value.available !== "boolean" || value.source !== "saved_canvas_preview") return false;
  if (value.available) {
    return typeof value.cache_key === "string" && /^[a-f0-9]{64}$/.test(value.cache_key) && value.mime_type === "image/png" &&
      isNonNegativeInteger(value.bytes) && isNonNegativeInteger(value.width) && isNonNegativeInteger(value.height) &&
      isCanonicalBase64(value.data_base64, value.bytes);
  }
  return value.cache_key === null && value.mime_type === null && value.bytes === null && value.width === null && value.height === null &&
    value.data_base64 === null;
}

/** Buffer の寛容な decode を避け、bytes と一致する canonical base64 だけを受け入れる。 */
function isCanonicalBase64(value: unknown, expectedBytes: number): value is string {
  if (typeof value !== "string") return false;
  const encodedLength = Math.ceil(expectedBytes / 3) * 4;
  if (!Number.isSafeInteger(encodedLength) || value.length !== encodedLength) return false;
  if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value)) return false;
  const decoded = Buffer.from(value, "base64");
  return decoded.length === expectedBytes && decoded.toString("base64") === value;
}

function hasExactKeys(value: Record<string, unknown>, keys: readonly string[]): boolean {
  const actual = Object.keys(value);
  return actual.length === keys.length && keys.every((key) => Object.hasOwn(value, key));
}

function hasOnlyKeys(value: Record<string, unknown>, keys: readonly string[]): boolean {
  return Object.keys(value).every((key) => keys.includes(key));
}

function isInteger(value: unknown): value is number { return typeof value === "number" && Number.isSafeInteger(value); }
function isIntegerInRange(value: unknown, minimum: number, maximum: number): value is number {
  return isInteger(value) && value >= minimum && value <= maximum;
}
function isNonNegativeInteger(value: unknown): value is number { return isInteger(value) && value >= 0; }
function isFiniteNumber(value: unknown): value is number { return typeof value === "number" && Number.isFinite(value); }
function isRecord(value: unknown): value is Record<string, unknown> { return typeof value === "object" && value !== null && !Array.isArray(value); }
