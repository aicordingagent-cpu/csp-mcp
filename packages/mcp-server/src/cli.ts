import { spawn } from "node:child_process";
import type { ServerConfig } from "./config.js";
import {
  CliProtocolError,
  isCliRequest,
  parseCliResponse,
  type CliRequest,
  type CliResponse,
} from "./protocol.js";

const MAX_REQUEST_BYTES = 128 * 1024;
const FORCE_KILL_DELAY_MS = 250;

type SpawnProcess = typeof spawn;
type SpawnedCli = ReturnType<typeof spawn>;

/** 実 OS pipe の回帰試験だけで stdin 書込み直前を同期するための hook。 */
type InvokeCliTestHooks = Readonly<{
  beforeStdinWrite?: (child: SpawnedCli) => Promise<void>;
}>;

/** 子プロセスの stdout/stderr/入力を、設定済み上限の内側で閉じる。 */
export async function invokeCli(
  request: CliRequest,
  config: ServerConfig,
  spawnProcess: SpawnProcess = spawn,
  testHooks: InvokeCliTestHooks = {},
): Promise<CliResponse> {
  const requestBody = Buffer.from(JSON.stringify(request));
  if (requestBody.length > MAX_REQUEST_BYTES) {
    throw new CliProtocolError("INVALID_REQUEST", "The parser CLI request exceeds the supported input limit.");
  }
  if (!isCliRequest(request)) {
    throw new CliProtocolError("INVALID_REQUEST", "The parser CLI request did not satisfy the shared request contract.");
  }

  return new Promise<CliResponse>((resolve, reject) => {
    let child;
    try {
      child = spawnProcess(config.cliPath, [], {
        shell: false,
        stdio: ["pipe", "pipe", "pipe"],
        windowsHide: true,
      });
    } catch {
      reject(new CliProtocolError("CLI_START_FAILED", "The parser CLI could not be started."));
      return;
    }

    let settled = false;
    let closed = false;
    let stdout = Buffer.alloc(0);
    let stderrBytes = 0;
    let forceKillTimer: NodeJS.Timeout | undefined;

    const timeout = setTimeout(() => {
      failAndTerminate(new CliProtocolError("PARSER_TIMEOUT", "Document inspection exceeded the configured timeout."));
    }, config.timeoutMs);

    const clearRequestTimeout = (): void => {
      clearTimeout(timeout);
    };
    const stopStreams = (): void => {
      // 制限到達後に pipe を流し続けてメモリを使わない。
      child.stdout.pause();
      child.stderr.pause();
      child.stdin.destroy();
    };
    const terminate = (): void => {
      stopStreams();
      if (!closed) child.kill("SIGTERM");
      forceKillTimer = setTimeout(() => {
        if (!closed) child.kill("SIGKILL");
      }, FORCE_KILL_DELAY_MS);
      forceKillTimer.unref();
    };
    const settleResolve = (response: CliResponse): void => {
      if (settled) return;
      settled = true;
      clearRequestTimeout();
      resolve(response);
    };
    const settleReject = (error: Error): void => {
      if (settled) return;
      settled = true;
      clearRequestTimeout();
      reject(error);
    };
    const failAndTerminate = (error: CliProtocolError): void => {
      if (settled) return;
      terminate();
      settleReject(error);
    };
    const rejectForLimit = (): void => {
      failAndTerminate(new CliProtocolError("OUTPUT_LIMIT_EXCEEDED", "The parser CLI exceeded the configured output limit."));
    };

    child.stdout.on("data", (chunk: Buffer) => {
      if (settled) return;
      const nextLength = stdout.length + chunk.length;
      if (nextLength > config.maxOutputBytes) {
        rejectForLimit();
        return;
      }
      stdout = Buffer.concat([stdout, chunk], nextLength);
    });
    child.stderr.on("data", (chunk: Buffer) => {
      if (settled) return;
      stderrBytes += chunk.length;
      if (stderrBytes > config.maxOutputBytes) rejectForLimit();
    });
    child.stdout.on("error", () => {
      failAndTerminate(new CliProtocolError("CLI_STREAM_FAILED", "The parser CLI stdout stream failed."));
    });
    child.stderr.on("error", () => {
      failAndTerminate(new CliProtocolError("CLI_STREAM_FAILED", "The parser CLI stderr stream failed."));
    });
    child.stdin.on("error", (error: NodeJS.ErrnoException) => {
      // 子が stdin を早期 close しても未処理 EPIPE で MCP server を落とさない。
      const code = error.code === "EPIPE" ? "CLI_STDIN_CLOSED" : "CLI_STDIN_FAILED";
      failAndTerminate(new CliProtocolError(code, "The parser CLI closed or failed its stdin stream."));
    });
    child.on("error", () => {
      settleReject(new CliProtocolError("CLI_START_FAILED", "The parser CLI could not be started."));
    });
    child.on("close", (code) => {
      closed = true;
      if (forceKillTimer !== undefined) clearTimeout(forceKillTimer);
      if (settled) return;
      let response: CliResponse;
      try {
        // request operation と異なる成功 result は、CLI 境界で fail-closed にする。
        response = parseCliResponse(stdout, request.operation);
      } catch (error) {
        settleReject(asProtocolError(error));
        return;
      }
      if (code !== 0 && response.ok) {
        settleReject(new CliProtocolError("INVALID_CLI_EXIT", "The parser CLI failed without an error response."));
        return;
      }
      if (code === 0 && !response.ok) {
        settleReject(new CliProtocolError("INVALID_CLI_EXIT", "The parser CLI returned an error with a success exit code."));
        return;
      }
      settleResolve(response);
    });

    const writeStdin = (): void => {
      try {
        child.stdin.end(requestBody);
      } catch {
        failAndTerminate(new CliProtocolError("CLI_STDIN_FAILED", "The parser CLI stdin stream could not be written."));
      }
    };
    if (testHooks.beforeStdinWrite === undefined) {
      writeStdin();
    } else {
      void testHooks.beforeStdinWrite(child).then(
        writeStdin,
        () => failAndTerminate(new CliProtocolError("CLI_STDIN_FAILED", "The parser CLI stdin stream could not be written.")),
      );
    }
  });
}

function asProtocolError(error: unknown): CliProtocolError {
  if (error instanceof CliProtocolError) return error;
  return new CliProtocolError("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid response.");
}
