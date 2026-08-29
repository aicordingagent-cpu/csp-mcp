import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import { createRequest, isCliRequest, parseCliResponse } from "./protocol.js";
import type { ServerConfig } from "./config.js";

const config: ServerConfig = {
  allowedRoots: [path.resolve("synthetic-allowed-root")],
  cacheDir: path.resolve("synthetic-cache-root"),
  cliPath: "csp-document-cli",
  timeoutMs: 1000,
  maxFileBytes: 1_048_576,
  maxOutputBytes: 1_048_576,
};

test("TypeScript は共有 request fixture の operation 別 closed schema を扱える", async () => {
  for (const name of [
    "request-inspect.json",
    "request-list-layers.json",
    "request-get-thumbnail.json",
  ]) {
    const fixture = await readFile(new URL(`../../../contracts/fixtures/${name}`, import.meta.url), "utf8");
    assert.equal(isCliRequest(JSON.parse(fixture)), true, name);
  }

  for (const name of [
    "request-inspect-with-cache-dir-invalid.json",
    "request-inspect-with-cursor-invalid.json",
    "request-list-layers-with-cache-dir-invalid.json",
    "request-get-thumbnail-with-cursor-invalid.json",
  ]) {
    const fixture = await readFile(new URL(`../../../contracts/fixtures/${name}`, import.meta.url), "utf8");
    assert.equal(isCliRequest(JSON.parse(fixture)), false, name);
  }

  const built = createRequest("list_layers", "__TEST_DOCUMENT__", config, { cursor: "offset:1", limit: 20 });
  assert.equal(built.schema_version, "1.0");
  assert.equal(built.cursor, "offset:1");
  assert.equal(built.limit, 20);
  assert.equal(isCliRequest(built), true);
});

test("TypeScript は共有 response fixture を構造化 response として読む", async () => {
  for (const name of [
    "response-inspect.json",
    "response-layers.json",
    "response-thumbnail-available.json",
    "response-thumbnail-unavailable.json",
    "response-error.json",
  ]) {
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

test("thumbnail成功payloadはbytes長とcanonical base64を厳密に一致させる", () => {
  const thumbnail = {
    schema_version: "1.0",
    ok: true,
    result: {
      operation: "get_thumbnail",
      available: true,
      source: "saved_canvas_preview",
      cache_key: "4c4b6a3be1314ab86138bef4314dde022e600960d8689a2c8f8631802d20dab6",
      mime_type: "image/png",
      bytes: 8,
      width: 16,
      height: 8,
      data_base64: "iVBORw0KGgo=",
    },
  };
  assert.doesNotThrow(() => parseCliResponse(Buffer.from(JSON.stringify(thumbnail)), "get_thumbnail"));

  const missingPayload = structuredClone(thumbnail) as { result: Record<string, unknown> };
  delete missingPayload.result.data_base64;
  assert.throws(() => parseCliResponse(Buffer.from(JSON.stringify(missingPayload))), /invalid response contract/);

  const wrongLength = structuredClone(thumbnail);
  wrongLength.result.bytes = 9;
  assert.throws(() => parseCliResponse(Buffer.from(JSON.stringify(wrongLength))), /invalid response contract/);
});
