#!/usr/bin/env node
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { loadConfig } from "./config.js";
import { createServer } from "./server.js";

async function main(): Promise<void> {
  const server = createServer(loadConfig());
  await server.connect(new StdioServerTransport());
}

void main().catch(() => {
  // 設定値や利用者パスを標準エラーへ漏らさない。
  console.error("csp-document-mcp: startup failed");
  process.exitCode = 1;
});
