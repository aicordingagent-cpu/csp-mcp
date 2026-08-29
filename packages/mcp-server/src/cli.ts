import { spawn } from "node:child_process";
import { promises as fs } from "node:fs";
import path from "node:path";
import type { ServerConfig } from "./config.js";
import { CliProtocolError, parseCliResponse, type CliRequest, type CliResponse } from "./protocol.js";

export async function invokeCli(request: CliRequest, config: ServerConfig): Promise<CliResponse> {
  return new Promise<CliResponse>((resolve, reject) => {
    const child = spawn(config.cliPath, [], {
      shell: false,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    let settled = false;
    let timedOut = false;
    let stdout = Buffer.alloc(0);
    let stderrBytes = 0;

    const timeout = setTimeout(() => {
      timedOut = true;
      child.kill("SIGTERM");
      settleReject(new CliProtocolError("PARSER_TIMEOUT", "Document inspection exceeded the configured timeout."));
    }, config.timeoutMs);

    const settleResolve = (response: CliResponse): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      resolve(response);
    };
    const settleReject = (error: Error): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      reject(error);
    };
    const rejectForLimit = (): void => {
      child.kill("SIGTERM");
      settleReject(new CliProtocolError("OUTPUT_LIMIT_EXCEEDED", "The parser CLI exceeded the configured output limit."));
    };

    child.stdout.on("data", (chunk: Buffer) => {
      stdout = Buffer.concat([stdout, chunk]);
      if (stdout.length > config.maxOutputBytes) rejectForLimit();
    });
    child.stderr.on("data", (chunk: Buffer) => {
      stderrBytes += chunk.length;
      if (stderrBytes > config.maxOutputBytes) rejectForLimit();
    });
    child.on("error", () => {
      settleReject(new CliProtocolError("CLI_START_FAILED", "The parser CLI could not be started."));
    });
    child.on("close", (code) => {
      if (settled) return;
      if (timedOut) {
        settleReject(new CliProtocolError("PARSER_TIMEOUT", "Document inspection exceeded the configured timeout."));
        return;
      }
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

    child.stdin.end(JSON.stringify(request));
  });
}

export async function readCachedThumbnail(cacheDir: string, cacheKey: string, maxOutputBytes: number): Promise<Buffer> {
  if (!/^[a-f0-9]{64}$/.test(cacheKey)) {
    throw new CliProtocolError("INVALID_CACHE_KEY", "The parser CLI returned an invalid cache key.");
  }
  const canonicalCache = await fs.realpath(cacheDir).catch(() => {
    throw new CliProtocolError("CACHE_READ_FAILED", "The thumbnail cache could not be read.");
  });
  const thumbnails = await fs.realpath(path.join(canonicalCache, "thumbnails")).catch(() => {
    throw new CliProtocolError("CACHE_READ_FAILED", "The thumbnail cache could not be read.");
  });
  if (!isWithin(canonicalCache, thumbnails)) {
    throw new CliProtocolError("CACHE_READ_FAILED", "The thumbnail cache is outside its configured root.");
  }
  const thumbnailPath = path.join(thumbnails, `${cacheKey}.png`);
  const stat = await fs.lstat(thumbnailPath).catch(() => {
    throw new CliProtocolError("CACHE_READ_FAILED", "The saved thumbnail could not be read from cache.");
  });
  if (!stat.isFile() || stat.isSymbolicLink() || stat.size > Math.floor(maxOutputBytes * 0.75)) {
    throw new CliProtocolError("OUTPUT_LIMIT_EXCEEDED", "The saved thumbnail exceeds the configured output limit.");
  }
  const realThumbnail = await fs.realpath(thumbnailPath).catch(() => {
    throw new CliProtocolError("CACHE_READ_FAILED", "The saved thumbnail could not be read from cache.");
  });
  if (!isWithin(thumbnails, realThumbnail)) {
    throw new CliProtocolError("CACHE_READ_FAILED", "The saved thumbnail is outside the configured cache.");
  }
  const bytes = await fs.readFile(realThumbnail).catch(() => {
    throw new CliProtocolError("CACHE_READ_FAILED", "The saved thumbnail could not be read from cache.");
  });
  if (!bytes.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))) {
    throw new CliProtocolError("INVALID_THUMBNAIL", "The saved CanvasPreview is not a PNG thumbnail.");
  }
  return bytes;
}

function isWithin(root: string, candidate: string): boolean {
  const relative = path.relative(root, candidate);
  return relative === "" || (!relative.startsWith(`..${path.sep}`) && relative !== "..");
}

function asProtocolError(error: unknown): CliProtocolError {
  if (error instanceof CliProtocolError) return error;
  return new CliProtocolError("INVALID_CLI_OUTPUT", "The parser CLI returned an invalid response.");
}
