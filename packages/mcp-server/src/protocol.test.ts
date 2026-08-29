import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import { Ajv2020 } from "ajv/dist/2020.js";
import {
  createRequest,
  isCliRequest,
  MAX_JSON_SAFE_INTEGER,
  MAX_CURSOR_BYTES,
  MAX_CURSOR_CODE_POINTS,
  MAX_PATH_BYTES,
  MAX_PATH_CODE_POINTS,
  parseCliResponse,
} from "./protocol.js";
import type { ServerConfig } from "./config.js";

const config: ServerConfig = {
  allowedRoots: [path.resolve("synthetic-allowed-root")],
  cacheDir: path.resolve("synthetic-cache-root"),
  cliPath: "csp-document-cli",
  timeoutMs: 1000,
  maxFileBytes: 1_048_576,
  maxOutputBytes: 1_048_576,
};
const utf8Encoder = new TextEncoder();
const stringBoundaryCases = [
  { name: "ASCII", unit: "a", utf8BytesPerCodePoint: 1 },
  { name: "日本語", unit: "あ", utf8BytesPerCodePoint: 3 },
  { name: "astral", unit: "😀", utf8BytesPerCodePoint: 4 },
] as const;

type BoundedRequestField = "path" | "allowed_root" | "cache_dir" | "cursor";

function requestWithBoundedString(
  field: BoundedRequestField,
  value: string,
): Record<string, unknown> {
  const common = {
    schema_version: "1.0",
    path: "__TEST_DOCUMENT__",
    allowed_roots: ["__TEST_ALLOWED_ROOT__"],
    limits: {
      max_file_bytes: 1024,
      timeout_ms: 10,
      max_output_bytes: 1024,
    },
  };
  switch (field) {
    case "path":
      return { ...common, operation: "inspect", path: value };
    case "allowed_root":
      return { ...common, operation: "inspect", allowed_roots: [value] };
    case "cache_dir":
      return { ...common, operation: "get_thumbnail", cache_dir: value };
    case "cursor":
      return { ...common, operation: "list_layers", cursor: value };
  }
}

function errorResponse(code: string, message: string): Record<string, unknown> {
  return {
    schema_version: "1.0",
    ok: false,
    error: { code, message, retryable: false },
  };
}

function assertStringLengthBoundaries(
  implementation: string,
  accepts: (request: unknown) => boolean,
): void {
  for (const { name, unit, utf8BytesPerCodePoint } of stringBoundaryCases) {
    for (const field of ["path", "allowed_root", "cache_dir", "cursor"] as const) {
      const maxCodePoints = field === "cursor" ? MAX_CURSOR_CODE_POINTS : MAX_PATH_CODE_POINTS;
      const maxBytes = field === "cursor" ? MAX_CURSOR_BYTES : MAX_PATH_BYTES;
      const accepted = unit.repeat(maxCodePoints);
      const rejected = unit.repeat(maxCodePoints + 1);
      const acceptedBytes = utf8Encoder.encode(accepted).byteLength;

      assert.equal(Array.from(accepted).length, maxCodePoints, name + " " + field + " code point count");
      assert.equal(
        acceptedBytes,
        maxCodePoints * utf8BytesPerCodePoint,
        name + " " + field + " UTF-8 byte count",
      );
      assert.ok(acceptedBytes <= maxBytes, name + " " + field + " must fit the byte cap");
      assert.equal(
        accepts(requestWithBoundedString(field, accepted)),
        true,
        implementation + " accepts " + name + " " + field + " at its boundary",
      );
      assert.equal(
        accepts(requestWithBoundedString(field, rejected)),
        false,
        implementation + " rejects " + name + " " + field + " above its boundary",
      );
    }
  }
}

test("TypeScript は共有 request fixture の operation 別 closed contract を扱える", async () => {
  for (const name of [
    "request-inspect.json",
    "request-list-layers.json",
    "request-get-thumbnail.json",
    "request-valid-u0085-path.json",
    "request-valid-ufeff-cursor.json",
  ]) {
    const fixture = await readFile(new URL(`../../../contracts/fixtures/${name}`, import.meta.url), "utf8");
    const request: unknown = JSON.parse(fixture);
    assert.ok(isCliRequest(request), `${name} must satisfy the shared request contract`);
    assert.equal(request.schema_version, "1.0");
  }

  const built = createRequest("list_layers", "__TEST_DOCUMENT__", config, { cursor: "offset:1", limit: 20 });
  assert.ok(isCliRequest(built));
  assert.equal(built.schema_version, "1.0");
  assert.equal(built.cursor, "offset:1");
  assert.equal(built.limit, 20);
});

test("TypeScript は共有 negative fixture の不正 field と operation 取り違えを拒否する", async () => {
  for (const name of [
    "request-invalid-inspect-cache-field.json",
    "request-invalid-list-layers-cache-field.json",
    "request-invalid-thumbnail-pagination-field.json",
    "request-invalid-additional-field.json",
    "request-inspect-with-cursor-invalid.json",
    "request-invalid-lone-high-surrogate-path.json",
    "request-invalid-lone-low-surrogate-cursor.json",
    "request-invalid-json-whitespace-path.json",
    "request-invalid-json-whitespace-cursor.json",
  ]) {
    const fixture = await readFile(new URL(`../../../contracts/fixtures/${name}`, import.meta.url), "utf8");
    assert.equal(isCliRequest(JSON.parse(fixture) as unknown), false, `${name} must be rejected`);
  }
});

test("TypeScript は ASCII・日本語・astral 文字の code-point と UTF-8 byte 境界を一致して検査する", () => {
  assertStringLengthBoundaries("TypeScript", isCliRequest);
});

test("Ajv は共有 Schema の ASCII・日本語・astral 文字境界を TypeScript と一致して検査する", async () => {
  const schema = JSON.parse(
    await readFile(new URL("../../../contracts/csp-document-cli.schema.json", import.meta.url), "utf8"),
  ) as object;
  const validate = new Ajv2020({ strict: false }).compile(schema);
  assertStringLengthBoundaries("Ajv", (request) => Boolean(validate(request)));
});

test("Ajv は共有 negative fixture を TypeScript と同じ受理集合で扱う", async () => {
  const schema = JSON.parse(
    await readFile(new URL("../../../contracts/csp-document-cli.schema.json", import.meta.url), "utf8"),
  ) as object;
  const validate = new Ajv2020({ strict: false }).compile(schema);
  for (const name of [
    "request-invalid-inspect-cache-field.json",
    "request-invalid-list-layers-cache-field.json",
    "request-invalid-thumbnail-pagination-field.json",
    "request-invalid-additional-field.json",
    "request-inspect-with-cursor-invalid.json",
    "request-invalid-lone-high-surrogate-path.json",
    "request-invalid-lone-low-surrogate-cursor.json",
    "request-invalid-json-whitespace-path.json",
    "request-invalid-json-whitespace-cursor.json",
  ]) {
    const fixture = await readFile(new URL("../../../contracts/fixtures/" + name, import.meta.url), "utf8");
    assert.equal(validate(JSON.parse(fixture) as unknown), false, name + " must be rejected by Ajv");
  }
  for (const name of ["request-valid-u0085-path.json", "request-valid-ufeff-cursor.json"]) {
    const fixture = await readFile(new URL("../../../contracts/fixtures/" + name, import.meta.url), "utf8");
    assert.equal(validate(JSON.parse(fixture) as unknown), true, name + " must be accepted by Ajv");
  }
  assert.equal(validate(requestWithBoundedString("path", "😀".repeat(MAX_PATH_CODE_POINTS))), true);
});

test("TypeScript は JSON whitespace だけを blank とし、U+0085 と U+FEFF を protocol 上は受理する", () => {
  for (const field of ["path", "allowed_root", "cache_dir", "cursor"] as const) {
    assert.equal(
      isCliRequest(requestWithBoundedString(field, " \t\r\n")),
      false,
      field + " rejects JSON whitespace-only input",
    );
    assert.equal(
      isCliRequest(requestWithBoundedString(field, "\u0085")),
      true,
      field + " accepts U+0085 as nonblank protocol input",
    );
    assert.equal(
      isCliRequest(requestWithBoundedString(field, "\uFEFF")),
      true,
      field + " accepts U+FEFF as nonblank protocol input",
    );
  }
});

test("Ajv は JSON whitespace だけを blank とし、U+0085 と U+FEFF を TypeScript と一致して扱う", async () => {
  const schema = JSON.parse(
    await readFile(new URL("../../../contracts/csp-document-cli.schema.json", import.meta.url), "utf8"),
  ) as object;
  const validate = new Ajv2020({ strict: false }).compile(schema);
  for (const field of ["path", "allowed_root", "cache_dir", "cursor"] as const) {
    assert.equal(validate(requestWithBoundedString(field, " \t\r\n")), false, field + " rejects JSON whitespace-only input");
    assert.equal(validate(requestWithBoundedString(field, "\u0085")), true, field + " accepts U+0085 as nonblank protocol input");
    assert.equal(validate(requestWithBoundedString(field, "\uFEFF")), true, field + " accepts U+FEFF as nonblank protocol input");
  }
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

test("CLI error の code/message は Schema・Ajv・TypeScript で非空かつ well-formed Unicode に一致する", async () => {
  const schema = JSON.parse(
    await readFile(new URL("../../../contracts/csp-document-cli.schema.json", import.meta.url), "utf8"),
  ) as object;
  const validate = new Ajv2020({ strict: false }).compile(schema);
  const cases = [
    { name: "normal non-empty", code: "INVALID_REQUEST", message: "The request is invalid.", accepted: true },
    { name: "valid astral strings", code: "😀", message: "The request is invalid 😀", accepted: true },
    { name: "empty code", code: "", message: "The request is invalid.", accepted: false },
    { name: "empty message", code: "INVALID_REQUEST", message: "", accepted: false },
    { name: "lone high surrogate code", code: "\ud800", message: "The request is invalid.", accepted: false },
    { name: "lone low surrogate message", code: "INVALID_REQUEST", message: "\udc00", accepted: false },
  ] as const;

  for (const testCase of cases) {
    const response = errorResponse(testCase.code, testCase.message);
    assert.equal(Boolean(validate(response)), testCase.accepted, `Ajv ${testCase.name}`);
    if (testCase.accepted) {
      assert.doesNotThrow(() => parseCliResponse(Buffer.from(JSON.stringify(response))));
    } else {
      assert.throws(
        () => parseCliResponse(Buffer.from(JSON.stringify(response))),
        /invalid response contract/,
        `TypeScript ${testCase.name}`,
      );
    }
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

test("公開 response の整数は Rust・Schema・TypeScript で JavaScript safe integer 範囲に一致する", async () => {
  const schema = JSON.parse(
    await readFile(new URL("../../../contracts/csp-document-cli.schema.json", import.meta.url), "utf8"),
  ) as object;
  const validate = new Ajv2020({ strict: false }).compile(schema);
  const signedMaximum = MAX_JSON_SAFE_INTEGER;
  const base = {
    schema_version: "1.0",
    ok: true,
    result: {
      operation: "inspect",
      format: "clip",
      file_size_bytes: signedMaximum,
      container_format_version: signedMaximum,
      external_chunk_count: signedMaximum,
      database_payload_bytes: signedMaximum,
    },
  };
  const cases = [
    { name: "2^53-1", response: base, accepted: true },
    {
      name: "2^53",
      response: {
        ...base,
        result: { ...base.result, container_format_version: MAX_JSON_SAFE_INTEGER + 1 },
      },
      accepted: false,
    },
    {
      name: "negative raw lower boundary",
      response: {
        schema_version: "1.0",
        ok: true,
        result: {
          operation: "list_layers",
          items: [{
            id: "1",
            parent_id: null,
            canvas_id: "1",
            name: null,
            depth: 0,
            drawing_order: 0,
            kind: { raw: -signedMaximum, classification: "synthetic" },
            visible: true,
            opacity: { raw: signedMaximum, normalized: 1 },
            blend_mode: { raw: signedMaximum, name: null },
            folder: false,
            children_count: 0,
          }],
          next_cursor: null,
        },
      },
      accepted: true,
    },
    {
      name: "negative raw below lower boundary",
      response: {
        schema_version: "1.0",
        ok: true,
        result: {
          operation: "list_layers",
          items: [{
            id: "1",
            parent_id: null,
            canvas_id: "1",
            name: null,
            depth: 0,
            drawing_order: 0,
            kind: { raw: -(signedMaximum + 1), classification: "synthetic" },
            visible: true,
            opacity: { raw: 0, normalized: 0 },
            blend_mode: { raw: 0, name: null },
            folder: false,
            children_count: 0,
          }],
          next_cursor: null,
        },
      },
      accepted: false,
    },
    {
      name: "thumbnail dimensions at upper boundary",
      response: {
        schema_version: "1.0",
        ok: true,
        result: {
          operation: "get_thumbnail",
          available: true,
          source: "saved_canvas_preview",
          cache_key: "0".repeat(64),
          mime_type: "image/png",
          bytes: 8,
          width: signedMaximum,
          height: signedMaximum,
          data_base64: "iVBORw0KGgo=",
        },
      },
      accepted: true,
    },
    {
      name: "thumbnail dimensions at 2^53",
      response: {
        schema_version: "1.0",
        ok: true,
        result: {
          operation: "get_thumbnail",
          available: true,
          source: "saved_canvas_preview",
          cache_key: "0".repeat(64),
          mime_type: "image/png",
          bytes: 8,
          width: MAX_JSON_SAFE_INTEGER + 1,
          height: 1,
          data_base64: "iVBORw0KGgo=",
        },
      },
      accepted: false,
    },
  ] as const;

  for (const testCase of cases) {
    assert.equal(Boolean(validate(testCase.response)), testCase.accepted, `Ajv ${testCase.name}`);
    if (testCase.accepted) {
      assert.doesNotThrow(() => parseCliResponse(Buffer.from(JSON.stringify(testCase.response))), `TypeScript ${testCase.name}`);
    } else {
      assert.throws(
        () => parseCliResponse(Buffer.from(JSON.stringify(testCase.response))),
        /invalid response contract/,
        `TypeScript ${testCase.name}`,
      );
    }
  }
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
