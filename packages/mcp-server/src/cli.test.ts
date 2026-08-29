import assert from "node:assert/strict";
import type { ChildProcess } from "node:child_process";
import { EventEmitter } from "node:events";
import { chmod, mkdtemp, writeFile } from "node:fs/promises";
import { PassThrough } from "node:stream";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { invokeCli } from "./cli.js";
import type { ServerConfig } from "./config.js";
import type { CliRequest } from "./protocol.js";

const config: ServerConfig = {
  allowedRoots: [path.resolve("synthetic-allowed-root")],
  cacheDir: path.resolve("synthetic-cache-root"),
  cliPath: "synthetic-cli",
  timeoutMs: 50,
  maxFileBytes: 1_048_576,
  maxOutputBytes: 4_096,
};

const request: CliRequest = {
  schema_version: "1.0",
  operation: "inspect",
  path: "__TEST_DOCUMENT__",
  allowed_roots: ["__TEST_ROOT__"],
  limits: { max_file_bytes: 1_024, timeout_ms: 50, max_output_bytes: 4_096 },
};

class FakeChild extends EventEmitter {
  public readonly stdin = new PassThrough();
  public readonly stdout = new PassThrough();
  public readonly stderr = new PassThrough();
  public readonly signals: string[] = [];

  public kill(signal?: NodeJS.Signals): boolean {
    if (signal !== undefined) this.signals.push(signal);
    return true;
  }
}

function fakeSpawner(child: FakeChild): typeof import("node:child_process").spawn {
  return (() => child) as unknown as typeof import("node:child_process").spawn;
}

/** 実 OS pipe を使う回帰試験だけで生成する、一時的な Node.js 子プロセス。 */
async function createNodeFixture(name: string, source: string): Promise<string> {
  const directory = await mkdtemp(path.join(tmpdir(), `csp-document-mcp-${name}-`));
  const executable = path.join(directory, `${name}.mjs`);
  await writeFile(executable, `#!${process.execPath}\n${source}`, "utf8");
  await chmod(executable, 0o700);
  return executable;
}

test("子 CLI が stdin を早期 close しても EPIPE を構造化エラーにする", async () => {
  const child = new FakeChild();
  const pending = invokeCli(request, config, fakeSpawner(child));
  queueMicrotask(() => {
    const error = Object.assign(new Error("broken pipe"), { code: "EPIPE" });
    child.stdin.emit("error", error);
  });
  await assert.rejects(pending, (error: unknown) => {
    return typeof error === "object" && error !== null && (error as { code?: string }).code === "CLI_STDIN_CLOSED";
  });
  assert.deepEqual(child.signals, ["SIGTERM"]);
});

test("実 OS pipe で stdin を早期 close しても EPIPE 後に次のCLI呼出しを続行できる", async (t) => {
  if (process.platform === "win32") {
    t.skip("この回帰は POSIX pipe の EPIPE を対象にする");
    return;
  }
  const earlyCloseCli = await createNodeFixture(
    "close-stdin",
    [
      'import { closeSync } from "node:fs";',
      "closeSync(0);",
      'process.stderr.write("stdin-closed\\n");',
      "setTimeout(() => process.exit(0), 1_000);",
    ].join("\n"),
  );
  const waitForClosedStdin = (child: ChildProcess) =>
    new Promise<void>((resolve, reject) => {
      const stderr = child.stderr;
      if (stderr === null) {
        reject(new Error("child stderr is unavailable"));
        return;
      }
      const onError = (): void => reject(new Error("child failed before closing stdin"));
      stderr.once("data", () => {
        child.off("error", onError);
        resolve();
      });
      child.once("error", onError);
    });

  await assert.rejects(
    invokeCli(
      request,
      { ...config, cliPath: earlyCloseCli, timeoutMs: 2_000 },
      undefined,
      { beforeStdinWrite: waitForClosedStdin },
    ),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "CLI_STDIN_CLOSED",
  );

  const successCli = await createNodeFixture(
    "successful-response",
    [
      "process.stdin.resume();",
      'process.stdin.on("end", () => {',
      "  process.stdout.write(JSON.stringify({",
      '    schema_version: "1.0", ok: true,',
      "    result: { operation: \"inspect\", format: \"clip\", file_size_bytes: 0, container_format_version: 0, external_chunk_count: 0, database_payload_bytes: 0 },",
      "  }));",
      "});",
    ].join("\n"),
  );
  const response = await invokeCli(request, { ...config, cliPath: successCli, timeoutMs: 2_000 });
  assert.equal(response.ok, true);
  if (response.ok) assert.equal(response.result.operation, "inspect");
});

test("timeout 後に SIGTERM と強制 SIGKILL を送る", async () => {
  const child = new FakeChild();
  await assert.rejects(
    invokeCli({ ...request, limits: { ...request.limits, timeout_ms: 10 } }, { ...config, timeoutMs: 10 }, fakeSpawner(child)),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "PARSER_TIMEOUT",
  );
  await new Promise((resolve) => setTimeout(resolve, 300));
  assert.deepEqual(child.signals, ["SIGTERM", "SIGKILL"]);
});

test("入力JSONが上限を超える場合は子CLIを起動しない", async () => {
  const oversized = { ...request, path: "x".repeat(128 * 1024) };
  await assert.rejects(
    invokeCli(oversized, config, (() => { throw new Error("must not spawn"); }) as typeof import("node:child_process").spawn),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "INVALID_REQUEST",
  );
});

test("共有契約外の lone surrogate request は子CLIを起動しない", async () => {
  const invalid = { ...request, path: "\uD800" };
  await assert.rejects(
    invokeCli(invalid, config, (() => { throw new Error("must not spawn"); }) as typeof import("node:child_process").spawn),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "INVALID_REQUEST",
  );
});

test("stdout 上限到達時は stream を停止して子CLIを終了する", async () => {
  const child = new FakeChild();
  const pending = invokeCli(request, { ...config, maxOutputBytes: 1_024 }, fakeSpawner(child));
  queueMicrotask(() => child.stdout.write(Buffer.alloc(1_025)));
  await assert.rejects(
    pending,
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "OUTPUT_LIMIT_EXCEEDED",
  );
  assert.deepEqual(child.signals, ["SIGTERM"]);
});

test("Node の stdout 上限は Rust println! の終端改行を含めて判定する", async () => {
  const response = JSON.stringify({
    schema_version: "1.0",
    ok: true,
    result: {
      operation: "inspect",
      format: "clip",
      file_size_bytes: 0,
      container_format_version: 0,
      external_chunk_count: 0,
      database_payload_bytes: 0,
    },
  });
  const cliPath = await createNodeFixture(
    "stdout-newline-boundary",
    [
      `const response = ${JSON.stringify(response + "\n")};`,
      "process.stdin.resume();",
      "process.stdin.on('end', () => process.stdout.write(response));",
    ].join("\n"),
  );
  const jsonOnlyBytes = Buffer.byteLength(response, "utf8");

  await assert.rejects(
    invokeCli(request, { ...config, cliPath, timeoutMs: 2_000, maxOutputBytes: jsonOnlyBytes }),
    (error: unknown) => typeof error === "object" && error !== null && (error as { code?: string }).code === "OUTPUT_LIMIT_EXCEEDED",
    "JSON body only is one byte too small because stdout contains a newline",
  );
  const accepted = await invokeCli(request, {
    ...config,
    cliPath,
    timeoutMs: 2_000,
    maxOutputBytes: jsonOnlyBytes + 1,
  });
  assert.equal(accepted.ok, true, "JSON plus newline exactly at the limit is accepted");
});
