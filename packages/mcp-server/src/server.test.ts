import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { access, chmod, mkdtemp, writeFile } from "node:fs/promises";
import test from "node:test";
import { tmpdir } from "node:os";
import path from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import type { ServerConfig } from "./config.js";
import {
  JSON_NON_BLANK_PATTERN,
  MAX_CURSOR_CODE_POINTS,
  MAX_PATH_CODE_POINTS,
  WELL_FORMED_UNICODE_PATTERN,
  type ThumbnailAvailableResult,
} from "./protocol.js";
import { createServer, responseWithinMcpOutputLimit, validateThumbnailPayload } from "./server.js";

/** MCP 経路の契約試験だけで使う、一時的な synthetic CLI。 */
async function createNodeFixture(name: string, source: string): Promise<string> {
  const directory = await mkdtemp(path.join(tmpdir(), `csp-document-mcp-${name}-`));
  const executable = path.join(directory, `${name}.mjs`);
  await writeFile(executable, `#!${process.execPath}\n${source}`, "utf8");
  await chmod(executable, 0o700);
  return executable;
}

async function withMcpClient(
  config: ServerConfig,
  callback: (client: Client) => Promise<void>,
): Promise<void> {
  const server = createServer(config);
  const client = new Client({ name: "csp-document-mcp-test-client", version: "0.1.0" });
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  try {
    await callback(client);
  } finally {
    await client.close();
    await server.close();
  }
}

function textContent(result: unknown): string {
  assert.ok(typeof result === "object" && result !== null, "tool response must be an object");
  const response = result as { content?: unknown };
  assert.ok(Array.isArray(response.content), "tool response must contain content");
  const content = response.content.find((item): item is { type: "text"; text: string } => (
    typeof item === "object" &&
    item !== null &&
    (item as { type?: unknown }).type === "text" &&
    typeof (item as { text?: unknown }).text === "string"
  ));
  assert.ok(content, "tool response must contain text content");
  return content.text;
}

test("MCP payload は base64 と JSON overhead を含めて上限内に閉じる", () => {
  const result = responseWithinMcpOutputLimit(
    {
      content: [
        { type: "image", data: "A".repeat(1_000), mimeType: "image/png" },
        { type: "text", text: "{}" },
      ],
    },
    1_024,
  );
  assert.equal(result.isError, true);
  const text = result.content.find((item) => item.type === "text");
  assert.ok(text && text.type === "text");
  assert.equal(JSON.parse(text.text).error.code, "OUTPUT_LIMIT_EXCEEDED");
});

test("Rust直返しのthumbnail payloadをhash照合し、cache pathnameを再読出ししない", () => {
  // 実画像ではない最小の PNG signature mock。ファイルシステムには置かない。
  const preview = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  const result: ThumbnailAvailableResult = {
    operation: "get_thumbnail",
    available: true,
    source: "saved_canvas_preview",
    cache_key: createHash("sha256").update(preview).digest("hex"),
    mime_type: "image/png",
    bytes: preview.length,
    width: 16,
    height: 8,
    data_base64: preview.toString("base64"),
  };
  assert.doesNotThrow(() => validateThumbnailPayload(result));
  assert.throws(
    () => validateThumbnailPayload({ ...result, cache_key: "0".repeat(64) }),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "CACHE_INTEGRITY_FAILED",
  );
});

test("MCP 公開 Schema と実呼出しは共有 Unicode/blank 境界を一致して検証する", async () => {
  const cliPath = await createNodeFixture(
    "mcp-protocol-boundaries",
    [
      "let input = '';",
      "process.stdin.setEncoding('utf8');",
      "process.stdin.on('data', (chunk) => { input += chunk; });",
      "process.stdin.on('end', () => {",
      "  const request = JSON.parse(input);",
      "  if (request.path === '\\u0085' || request.path === '\\uFEFF') {",
      "    process.stdout.write(JSON.stringify({ schema_version: '1.0', ok: false, error: { code: 'PATH_MUST_BE_ABSOLUTE', message: 'synthetic downstream absolute-path rejection', retryable: false } }));",
      "    process.exitCode = 1;",
      "    return;",
      "  }",
      "  const result = request.operation === 'list_layers'",
      "    ? { operation: 'list_layers', items: [], next_cursor: null }",
      "    : { operation: 'inspect', format: 'clip', file_size_bytes: 0, container_format_version: 0, external_chunk_count: 0, database_payload_bytes: 0 };",
      "  process.stdout.write(JSON.stringify({ schema_version: '1.0', ok: true, result }));",
      "});",
    ].join("\n"),
  );
  const config: ServerConfig = {
    allowedRoots: ["/synthetic-allowed-root"],
    cacheDir: "/synthetic-cache-root",
    cliPath,
    timeoutMs: 2_000,
    maxFileBytes: 1_048_576,
    maxOutputBytes: 1_048_576,
  };

  await withMcpClient(config, async (client) => {
    const tools = (await client.listTools()).tools;
    assert.deepEqual(
      tools.map((tool) => tool.name).sort(),
      ["csp_get_thumbnail", "csp_inspect_document", "csp_list_layers"],
      "公開 tool は3件だけで、意図しない第四 tool を公開してはならない",
    );
    const inspectTool = tools.find((tool) => tool.name === "csp_inspect_document");
    const listTool = tools.find((tool) => tool.name === "csp_list_layers");
    const thumbnailTool = tools.find((tool) => tool.name === "csp_get_thumbnail");
    assert.ok(inspectTool && listTool && thumbnailTool, "all public tools must be listed");

    for (const tool of [inspectTool, listTool, thumbnailTool]) {
      assert.equal(
        (tool.inputSchema as Record<string, unknown>).additionalProperties,
        false,
        tool.name + " must publish a closed input schema",
      );
    }

    const inspectPathSchema = inspectTool.inputSchema.properties?.path as Record<string, unknown>;
    const listPathSchema = listTool.inputSchema.properties?.path as Record<string, unknown>;
    const cursorSchema = listTool.inputSchema.properties?.cursor as Record<string, unknown>;
    for (const schema of [inspectPathSchema, listPathSchema]) {
      assert.equal(schema.minLength, 1);
      assert.equal(schema.maxLength, MAX_PATH_CODE_POINTS);
      assert.deepEqual(schema.allOf, [
        { pattern: JSON_NON_BLANK_PATTERN },
        { pattern: WELL_FORMED_UNICODE_PATTERN },
      ]);
    }
    assert.equal(cursorSchema.minLength, 1);
    assert.equal(cursorSchema.maxLength, MAX_CURSOR_CODE_POINTS);
    assert.deepEqual(cursorSchema.allOf, [
      { pattern: JSON_NON_BLANK_PATTERN },
      { pattern: WELL_FORMED_UNICODE_PATTERN },
    ]);

    for (const [name, tool, argumentsValue] of [
      ["1025 ASCII path", "csp_inspect_document", { path: "a".repeat(MAX_PATH_CODE_POINTS + 1) }],
      ["65 ASCII cursor", "csp_list_layers", { path: "document", cursor: "c".repeat(MAX_CURSOR_CODE_POINTS + 1) }],
      ["lone surrogate path", "csp_inspect_document", { path: "\uD800" }],
      ["JSON whitespace path", "csp_inspect_document", { path: " \t\r\n" }],
    ] as const) {
      const result = await client.callTool({ name: tool, arguments: argumentsValue });
      assert.equal(result.isError, true, name + " must be rejected at the MCP entrance");
      assert.match(textContent(result), /Input validation error/);
    }

    const astralPath = "😀".repeat(MAX_PATH_CODE_POINTS);
    const astralCursor = "😀".repeat(MAX_CURSOR_CODE_POINTS);
    assert.equal(Array.from(astralPath).length, MAX_PATH_CODE_POINTS);
    assert.equal(new TextEncoder().encode(astralPath).byteLength, 4_096);
    assert.equal(Array.from(astralCursor).length, MAX_CURSOR_CODE_POINTS);
    assert.equal(new TextEncoder().encode(astralCursor).byteLength, 256);
    assert.notEqual(
      (await client.callTool({ name: "csp_inspect_document", arguments: { path: astralPath } })).isError,
      true,
      "1024 valid astral path must reach the CLI",
    );
    assert.notEqual(
      (await client.callTool({ name: "csp_list_layers", arguments: { path: astralPath, cursor: astralCursor } })).isError,
      true,
      "64 valid astral cursor must reach the CLI",
    );

    for (const value of ["\u0085", "\uFEFF"]) {
      const result = await client.callTool({ name: "csp_inspect_document", arguments: { path: value } });
      assert.equal(result.isError, true, "non-JSON whitespace paths must reach downstream validation");
      assert.equal(JSON.parse(textContent(result)).error.code, "PATH_MUST_BE_ABSOLUTE");
    }
  });
});

test("MCP は未知 field と別 operation field を CLI 起動前に拒否する", async () => {
  const directory = await mkdtemp(path.join(tmpdir(), "csp-document-mcp-closed-input-"));
  const invocationMarker = path.join(directory, "cli-invoked");
  const cliPath = await createNodeFixture(
    "closed-input-cli",
    [
      'import { writeFileSync } from "node:fs";',
      `const marker = ${JSON.stringify(invocationMarker)};`,
      "process.stdin.resume();",
      "process.stdin.on('end', () => {",
      '  writeFileSync(marker, "invoked", "utf8");',
      "  process.stdout.write(JSON.stringify({ schema_version: '1.0', ok: true, result: { operation: 'inspect', format: 'clip', file_size_bytes: 0, container_format_version: 0, external_chunk_count: 0, database_payload_bytes: 0 } }));",
      "});",
    ].join("\n"),
  );
  const config: ServerConfig = {
    allowedRoots: ["/synthetic-allowed-root"],
    cacheDir: "/synthetic-cache-root",
    cliPath,
    timeoutMs: 2_000,
    maxFileBytes: 1_048_576,
    maxOutputBytes: 1_048_576,
  };

  await withMcpClient(config, async (client) => {
    for (const [name, tool, argumentsValue] of [
      ["inspect cursor", "csp_inspect_document", { path: "document", cursor: "offset:0" }],
      ["list cache_dir", "csp_list_layers", { path: "document", cache_dir: "/synthetic-cache-root" }],
      ["thumbnail limit", "csp_get_thumbnail", { path: "document", limit: 1 }],
      ["unknown field", "csp_inspect_document", { path: "document", unexpected: true }],
    ] as const) {
      const result = await client.callTool({ name: tool, arguments: argumentsValue });
      assert.equal(result.isError, true, name + " must be rejected at the MCP entrance");
      assert.match(textContent(result), /Input validation error/);
    }
  });

  await assert.rejects(access(invocationMarker), "invalid MCP input must not spawn the CLI");
});
