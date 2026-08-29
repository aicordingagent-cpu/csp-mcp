import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { loadConfig } from "./config.js";

test("設定は許可ルートとキャッシュを絶対パスで要求する", () => {
  assert.throws(() => loadConfig({}), /allowed document root/);
  assert.throws(
    () => loadConfig({ CSP_DOCUMENT_ALLOWED_ROOTS: "relative", CSP_DOCUMENT_CACHE_DIR: path.resolve("synthetic-cache") }),
    /absolute allowed document root/,
  );
  assert.throws(
    () => loadConfig({ CSP_DOCUMENT_ALLOWED_ROOTS: path.resolve("synthetic-documents"), CSP_DOCUMENT_CACHE_DIR: "relative" }),
    /absolute thumbnail cache directory/,
  );
});

test("設定は OS の path delimiter で複数許可ルートを分割する", () => {
  const config = loadConfig({
    CSP_DOCUMENT_ALLOWED_ROOTS: [path.resolve("synthetic-documents-a"), path.resolve("synthetic-documents-b")].join(path.delimiter),
    CSP_DOCUMENT_CACHE_DIR: path.resolve("synthetic-thumbnail-cache"),
    CSP_DOCUMENT_TIMEOUT_MS: "2500",
  });
  assert.deepEqual(config.allowedRoots, [path.resolve("synthetic-documents-a"), path.resolve("synthetic-documents-b")]);
  assert.equal(config.timeoutMs, 2500);
});

test("macOS system alias の cache path は Rust の capability 検証まで語彙的に保持する", () => {
  const config = loadConfig({
    CSP_DOCUMENT_ALLOWED_ROOTS: path.resolve("synthetic-documents"),
    CSP_DOCUMENT_CACHE_DIR: "/tmp/csp-document-synthetic-cache",
  });

  assert.equal(config.cacheDir, "/tmp/csp-document-synthetic-cache");
});
