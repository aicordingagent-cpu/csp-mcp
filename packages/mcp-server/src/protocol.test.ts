import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import { createRequest, parseCliResponse } from "./protocol.js";
import type { ServerConfig } from "./config.js";

const config: ServerConfig = {
  allowedRoots: [path.resolve("synthetic-allowed-root")],
  cacheDir: path.resolve("synthetic-cache-root"),
  cliPath: "csp-document-cli",
  timeoutMs: 1000,
  maxFileBytes: 1_048_576,
  maxOutputBytes: 1_048_576,
};

test("TypeScript は共有 request fixture と schema version を扱える", async () => {
  const fixture = await readFile(
    new URL("../../../contracts/fixtures/request-list-layers.json", import.meta.url),
    "utf8",
  );
  const request = JSON.parse(fixture) as Record<string, unknown>;
  assert.equal(request.schema_version, "1.0");
  assert.equal(request.operation, "list_layers");
  assert.equal(Array.isArray(request.allowed_roots), true);

  const built = createRequest("list_layers", "__TEST_DOCUMENT__", config, { cursor: "offset:1", limit: 20 });
  assert.equal(built.schema_version, "1.0");
  assert.equal(built.cursor, "offset:1");
  assert.equal(built.limit, 20);
});

test("TypeScript は共有 response fixture を構造化 response として読む", async () => {
  for (const name of ["response-inspect.json", "response-layers.json", "response-error.json"]) {
    const text = await readFile(new URL(`../../../contracts/fixtures/${name}`, import.meta.url), "utf8");
    const response = parseCliResponse(Buffer.from(text));
    assert.equal(response.schema_version, "1.0");
  }
});

test("CLI stdout の JSON 1件制約を破る出力を拒否する", () => {
  assert.throws(
    () => parseCliResponse(Buffer.from('{"schema_version":"1.0","ok":true,"result":{}}\n{}')),
    /valid JSON response/,
  );
});

test("成功 result の operation・必須 field・追加 field を fail-closed にする", () => {
  const inspect = {
    schema_version: "1.0",
    ok: true,
    result: {
      operation: "inspect",
      format: "clip",
      file_size_bytes: 1,
      container_format_version: 1,
      external_chunk_count: 0,
      database_payload_bytes: 0,
    },
  };
  assert.throws(
    () => parseCliResponse(Buffer.from(JSON.stringify(inspect)), "get_thumbnail"),
    /different operation/,
  );

  const missing = structuredClone(inspect) as { result: Record<string, unknown> };
  delete missing.result.database_payload_bytes;
  assert.throws(() => parseCliResponse(Buffer.from(JSON.stringify(missing))), /invalid response contract/);

  const additional = structuredClone(inspect);
  Object.assign(additional.result, { unexpected: true });
  assert.throws(() => parseCliResponse(Buffer.from(JSON.stringify(additional))), /invalid response contract/);
});
