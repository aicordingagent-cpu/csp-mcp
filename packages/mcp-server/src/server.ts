import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import { invokeCli, readCachedThumbnail } from "./cli.js";
import type { ServerConfig } from "./config.js";
import { createRequest, CliProtocolError, type Operation } from "./protocol.js";

type ToolResponse = {
  content: Array<{ type: "text"; text: string } | { type: "image"; data: string; mimeType: string }>;
  isError?: boolean;
};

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
      inputSchema: { path: z.string().min(1) },
    },
    async ({ path: documentPath }): Promise<ToolResponse> => executeTextTool("inspect", documentPath, config),
  );
  server.registerTool(
    "csp_list_layers",
    {
      title: "CSP レイヤーを一覧",
      description: "許可済み .clip 文書の検証済みレイヤーツリーをページ単位で返します。原本は変更しません。",
      inputSchema: {
        path: z.string().min(1),
        cursor: z.string().min(1).optional(),
        limit: z.number().int().min(1).max(500).optional(),
      },
    },
    async ({ path: documentPath, cursor, limit }): Promise<ToolResponse> =>
      executeTextTool("list_layers", documentPath, config, { cursor, limit }),
  );
  server.registerTool(
    "csp_get_thumbnail",
    {
      title: "保存済み CSP サムネイルを取得",
      description: "新規レンダリングを行わず、文書に保存済みの CanvasPreview だけを content-addressed cache 経由で返します。",
      inputSchema: { path: z.string().min(1) },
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
    return {
      content: [{ type: "text", text: JSON.stringify(response) }],
    };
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
      return { content: [{ type: "text", text: JSON.stringify(response) }] };
    }
    if (typeof result.cache_key !== "string" || result.mime_type !== "image/png") {
      return errorResponse("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid thumbnail response.", false);
    }
    const thumbnail = await readCachedThumbnail(config.cacheDir, result.cache_key, config.maxOutputBytes);
    return {
      content: [
        { type: "image", data: thumbnail.toString("base64"), mimeType: "image/png" },
        { type: "text", text: JSON.stringify(response) },
      ],
    };
  } catch (error) {
    return protocolErrorResponse(error);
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

function protocolErrorResponse(error: unknown): ToolResponse {
  if (error instanceof CliProtocolError) {
    return errorResponse(error.code, error.message, false);
  }
  return errorResponse("MCP_INTERNAL_ERROR", "The MCP server could not complete the read-only inspection.", false);
}
