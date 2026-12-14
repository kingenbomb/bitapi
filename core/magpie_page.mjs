// Run the reviewed standalone service with a private, authenticated loopback transport.
// Only the parent keeps the two service credentials. Nothing is passed on the command line.
import http from "node:http";
import { randomBytes } from "node:crypto";
import { syncBuiltinESMExports } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { writeFileSync } from "node:fs";

const [root, dataDir] = process.argv.slice(2);
const secret = randomBytes(32).toString("hex");
const createServer = http.createServer;
// The stock service lets local browsers navigate to its index to obtain its API key.
// In a multi-user deployment, admit only calls from the authenticated admin bridge.
http.createServer = handler => createServer((req, res) => {
  if (req.headers["x-bitapi-page"] !== secret || !req.url.startsWith("/api/")) {
    res.writeHead(403);
    return res.end();
  }
  delete req.headers["x-bitapi-page"];
  return handler(req, res);
});
syncBuiltinESMExports();

// Don't contact a local Magpie instance, fetch an SDK or start an update on first enable.
try {
  const settings = { autoSyncProviders:false, bankAutoUpdate:false, sdkAutoUpdate:false };
  writeFileSync(join(dataDir, "state.json"), JSON.stringify({ settings }), {flag:"wx", mode:0o600});
} catch (e) {
  if (e.code !== "EEXIST") throw e;
}
const { startService } = await import(pathToFileURL(join(root, "lib/server.mjs")));
const engine = await import(pathToFileURL(join(root, "lib/engine/index.mjs")));
// Refresh reference data independently. Never download or execute an unreviewed detector SDK.
const service = await startService({
  port:0, standalone:true, dataDir, configDir:dataDir,
  engine:{...engine, loadSdk:() => engine.loadSdk(), checkSdkUpdate:async () => ({updated:false})}
});
if (service.role !== "primary") throw Error("Another process owns the plugin data directory");
process.stdout.write(JSON.stringify({port:service.port, key:service.key, secret}) + "\n");
process.stdin.resume();
process.stdin.on("end", async () => {
  try { await service.close(); } finally { process.exit(0); }
});
