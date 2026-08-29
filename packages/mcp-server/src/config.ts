import path from "node:path";

export interface ServerConfig {
  allowedRoots: string[];
  cacheDir: string;
  cliPath: string;
  timeoutMs: number;
  maxFileBytes: number;
  maxOutputBytes: number;
}

const DEFAULT_TIMEOUT_MS = 10_000;
const DEFAULT_MAX_FILE_BYTES = 512 * 1024 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES = 8 * 1024 * 1024;

export function loadConfig(env: NodeJS.ProcessEnv = process.env): ServerConfig {
  const allowedRoots = parseAllowedRoots(env.CSP_DOCUMENT_ALLOWED_ROOTS);
  const cacheDir = requireAbsolutePath(env.CSP_DOCUMENT_CACHE_DIR, "thumbnail cache directory");

  return {
    allowedRoots,
    cacheDir,
    cliPath: env.CSP_DOCUMENT_CLI?.trim() || "csp-document-cli",
    timeoutMs: parseBoundedInteger(
      env.CSP_DOCUMENT_TIMEOUT_MS,
      DEFAULT_TIMEOUT_MS,
      10,
      60_000,
      "timeout",
    ),
    maxFileBytes: parseBoundedInteger(
      env.CSP_DOCUMENT_MAX_FILE_BYTES,
      DEFAULT_MAX_FILE_BYTES,
      1_024,
      8 * 1024 * 1024 * 1024,
      "file-size limit",
    ),
    maxOutputBytes: parseBoundedInteger(
      env.CSP_DOCUMENT_MAX_OUTPUT_BYTES,
      DEFAULT_MAX_OUTPUT_BYTES,
      1_024,
      16 * 1024 * 1024,
      "output limit",
    ),
  };
}

function parseAllowedRoots(value: string | undefined): string[] {
  if (!value?.trim()) {
    throw new Error("At least one allowed document root must be configured.");
  }
  return value.split(path.delimiter).map((entry) => requireAbsolutePath(entry, "allowed document root"));
}

function requireAbsolutePath(value: string | undefined, label: string): string {
  if (!value?.trim() || !path.isAbsolute(value)) {
    throw new Error(`A valid absolute ${label} is required.`);
  }
  // macOS の /tmp と /var は Rust 側が root FD から固定 system alias の target FD を検証・保持する。
  // ここで realpath 化すると、その capability 境界を Node 側へ戻してしまう。
  return path.normalize(value);
}

function parseBoundedInteger(
  rawValue: string | undefined,
  fallback: number,
  minimum: number,
  maximum: number,
  label: string,
): number {
  if (rawValue === undefined || rawValue.trim() === "") {
    return fallback;
  }
  const value = Number(rawValue);
  if (!Number.isSafeInteger(value) || value < minimum || value > maximum) {
    throw new Error(`The ${label} must be an integer within the supported range.`);
  }
  return value;
}
