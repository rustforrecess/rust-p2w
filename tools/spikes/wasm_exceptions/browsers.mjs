// Serves page.html and errors.wasm, prints what each browser reports.
//
//   node browsers.mjs DIR_WITH_WASM                 serve; open the address by hand
//   node browsers.mjs DIR_WITH_WASM NAME=EXE ...    launch each browser headless
//
// NAME is chrome, firefox or webkit. webkit is Playwright's build: Safari's
// engine, not Safari.
import { createServer } from "node:http";
import { readFileSync, mkdtempSync } from "node:fs";
import { spawn } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [dir, ...browsers] = process.argv.slice(2);
const here = import.meta.dirname;
let report = (text) => console.log(text + "\n");
const server = createServer((req, res) => {
  if (req.method === "POST") {
    let body = "";
    req.on("data", (d) => (body += d));
    req.on("end", () => { res.end(); report(body); });
  } else if (req.url === "/errors.wasm") {
    res.setHeader("content-type", "application/wasm");
    res.end(readFileSync(join(dir, "errors.wasm")));
  } else if (req.url === "/") {
    res.setHeader("content-type", "text/html");
    res.end(readFileSync(join(here, "page.html")));
  } else { res.statusCode = 404; res.end(); }
});
// On this machine only, unless it is run by hand for another device.
await new Promise((r) => server.listen(browsers.length ? 0 : 8123, browsers.length ? "127.0.0.1" : "0.0.0.0", r));
const url = `http://127.0.0.1:${server.address().port}/`;
if (!browsers.length) console.log(`open ${url}, or port 8123 of this machine from another device`);

let failed = false;
for (const b of browsers) {
  const at = b.indexOf("=");
  const name = b.slice(0, at), exe = b.slice(at + 1);
  const profile = mkdtempSync(join(tmpdir(), "wasm-exc-"));
  const args = {
    chrome: ["--headless=new", `--user-data-dir=${profile}`, "--no-first-run", url],
    firefox: ["--headless", "--no-remote", "--profile", profile, url],
    webkit: ["--headless", `--user-data-dir=${profile}`, url],
  }[name];
  const done = new Promise((r) => (report = r));
  const child = spawn(exe, args, { stdio: "ignore" });
  const text = await Promise.race([done, new Promise((r) => setTimeout(r, 60000, "FAIL no answer in 60 s"))]);
  child.kill();
  failed ||= text.includes("FAIL");
  console.log(`--- ${name}\n${text}`);
}
if (browsers.length) process.exit(failed ? 1 : 0);
