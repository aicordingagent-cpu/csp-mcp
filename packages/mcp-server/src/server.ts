import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { createHash } from "node:crypto";
import { z } from "zod/v4";
import { invokeCli } from "./cli.js";
import type { ServerConfig } from "./config.js";
import {
  createRequest,
  CliProtocolError,
  isProtocolCursorString,
  isProtocolPathString,
  JSON_NON_BLANK_PATTERN,
  MAX_CURSOR_CODE_POINTS,
  MAX_PATH_CODE_POINTS,
  WELL_FORMED_UNICODE_PATTERN,
  type Operation,
  type ThumbnailAvailableResult,
} from "./protocol.js";

type ToolResponse = {
  content: Array<{ type: "text"; text: string } | { type: "image"; data: string; mimeType: string }>;
  isError?: boolean;
};

/**
 * Zod の UTF-16 `.max()` は astral 文字を code point より多く数えるため使わない。
 * 実行時は protocol.ts の helper、公開 JSON Schema は metadata で共有契約を表す。
 */
const protocolPathInputSchema = z.string()
  .refine(isProtocolPathString, { message: "Path must satisfy the shared CSP protocol string contract." })
  .meta({
    minLength: 1,
    maxLength: MAX_PATH_CODE_POINTS,
    allOf: [
      { pattern: JSON_NON_BLANK_PATTERN },
      { pattern: WELL_FORMED_UNICODE_PATTERN },
    ],
  });

const protocolCursorInputSchema = z.string()
  .refine(isProtocolCursorString, { message: "Cursor must satisfy the shared CSP protocol string contract." })
  .meta({
    minLength: 1,
    maxLength: MAX_CURSOR_CODE_POINTS,
    allOf: [
      { pattern: JSON_NON_BLANK_PATTERN },
      { pattern: WELL_FORMED_UNICODE_PATTERN },
    ],
  });

/**
 * raw shape は Zod が未知 field を strip し得る。公開 MCP 契約・実行時検証ともに
 * closed object にして、別 operation の field も CLI 起動前に fail-close する。
 */
const inspectToolInputSchema = z.strictObject({ path: protocolPathInputSchema });
const listLayersToolInputSchema = z.strictObject({
  path: protocolPathInputSchema,
  cursor: protocolCursorInputSchema.optional(),
  limit: z.number().int().min(1).max(500).optional(),
});
const thumbnailToolInputSchema = z.strictObject({ path: protocolPathInputSchema });

export function createServer(config: ServerConfig): McpServer {
  const server = new McpServer({
    name: "csp-document-mcp",
    version: "0.1.0",
  });

  server.registerTool(
    "csp_inspect_document",
    {
      title: "CSP 文書を検査",
      description: "許可済み .clip 文書を read-only parser で検査します。原本は変更しません。",
      inputSchema: inspectToolInputSchema,
    },
    async ({ path: documentPath }): Promise<ToolResponse> => executeTextTool("inspect", documentPath, config),
  );
  server.registerTool(
    "csp_list_layers",
    {
      title: "CSP レイヤーを一覧",
      description: "許可済み .clip 文書の検証済みレイヤーツリーをページ単位で返します。原本は変更しません。",
      inputSchema: listLayersToolInputSchema,
    },
    async ({ path: documentPath, cursor, limit }): Promise<ToolResponse> =>
      executeTextTool("list_layers", documentPath, config, { cursor, limit }),
  );
  server.registerTool(
    "csp_get_thumbnail",
    {
      title: "保存済み CSP サムネイルを取得",
      description: "新規レンダリングを行わず、文書に保存済みの CanvasPreview だけを content-addressed cache 経由で返します。",
      inputSchema: thumbnailToolInputSchema,
    },
    async ({ path: documentPath }): Promise<ToolResponse> => executeThumbnailTool(documentPath, config),
  );

  return server;
}

async function executeTextTool(
  operation: Exclude<Operation, "get_thumbnail">,
  documentPath: string,
  config: ServerConfig,
  options: { cursor?: string; limit?: number } = {},
): Promise<ToolResponse> {
  try {
    const response = await invokeCli(createRequest(operation, documentPath, config, options), config);
    if (!response.ok) return errorResponse(response.error.code, response.error.message, response.error.retryable);
    return responseWithinMcpOutputLimit({
      content: [{ type: "text", text: JSON.stringify(response) }],
    }, config.maxOutputBytes);
  } catch (error) {
    return protocolErrorResponse(error);
  }
}

async function executeThumbnailTool(documentPath: string, config: ServerConfig): Promise<ToolResponse> {
  try {
    const response = await invokeCli(createRequest("get_thumbnail", documentPath, config), config);
    if (!response.ok) return errorResponse(response.error.code, response.error.message, response.error.retryable);
    const result = response.result;
    if (result.operation !== "get_thumbnail" || typeof result.available !== "boolean") {
      return errorResponse("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid thumbnail response.", false);
    }
    if (!result.available) {
      return responseWithinMcpOutputLimit({ content: [{ type: "text", text: JSON.stringify(response) }] }, config.maxOutputBytes);
    }
    if (typeof result.cache_key !== "string" || result.mime_type !== "image/png" || typeof result.data_base64 !== "string") {
      return errorResponse("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid thumbnail response.", false);
    }
    validateThumbnailPayload(result);
    // CLI response の payload を使う。cache の pathname を Node 側で再解決・再 open しない。
    const { data_base64: _payload, ...metadata } = result;
    return responseWithinMcpOutputLimit({
      content: [
        { type: "image", data: result.data_base64, mimeType: "image/png" },
        { type: "text", text: JSON.stringify({ schema_version: response.schema_version, ok: true, result: metadata }) },
      ],
    }, config.maxOutputBytes);
  } catch (error) {
    return protocolErrorResponse(error);
  }
}

/** CLI が渡した preview bytes と content address を照合してから MCP image に渡す。 */
export function validateThumbnailPayload(result: ThumbnailAvailableResult): void {
  const thumbnail = Buffer.from(result.data_base64, "base64");
  if (thumbnail.length !== result.bytes) {
    throw new CliProtocolError("CACHE_INTEGRITY_FAILED", "The saved thumbnail length did not match its metadata.");
  }
  if (!thumbnail.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))) {
    throw new CliProtocolError("INVALID_THUMBNAIL", "The saved CanvasPreview is not a PNG thumbnail.");
  }
  if (createHash("sha256").update(thumbnail).digest("hex") !== result.cache_key) {
    throw new CliProtocolError("CACHE_INTEGRITY_FAILED", "The saved thumbnail did not match its content address.");
  }
}

function errorResponse(code: string, message: string, retryable: boolean): ToolResponse {
  return {
    isError: true,
    content: [
      {
        type: "text",
        text: JSON.stringify({
          schema_version: "1.0",
          ok: false,
          error: { code, message, retryable },
        }),
      },
    ],
  };
}

/** base64/image/content JSON を含む実際の MCP tool payload を上限内に閉じる。 */
export function responseWithinMcpOutputLimit(response: ToolResponse, maxOutputBytes: number): ToolResponse {
  if (Buffer.byteLength(JSON.stringify(response), "utf8") <= maxOutputBytes) return response;
  return errorResponse("OUTPUT_LIMIT_EXCEEDED", "The MCP tool response exceeds the configured output limit.", false);
}

function protocolErrorResponse(error: unknown): ToolResponse {
  if (error instanceof CliProtocolError) {
    return errorResponse(error.code, error.message, false);
  }
  return errorResponse("MCP_INTERNAL_ERROR", "The MCP server could not complete the read-only inspection.", false);
}
