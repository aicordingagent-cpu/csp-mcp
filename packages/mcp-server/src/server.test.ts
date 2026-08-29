import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { responseWithinMcpOutputLimit, validateThumbnailPayload } from "./server.js";
import type { ThumbnailAvailableResult } from "./protocol.js";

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
