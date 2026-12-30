// Opens a page in an invisible browser and prints once a second what the viewer
// reports about itself. The last line sums that up. Needs nothing but Node 22.
// Usage: node browser.mjs BROWSER URL SECONDS SCREENSHOT.png [BUTTON]
// Clicks the button for the sound BUTTON when half of the time is over.
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [program, url, seconds, screenshot, button] = process.argv.slice(2);
const profile = mkdtempSync(join(tmpdir(), "nativecast-browser-"));
// A group of its own, so that its helpers end as well.
const browser = spawn(program, [
  "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run",
  "--autoplay-policy=no-user-gesture-required", "--window-size=1280,800",
  ...(process.env.BROWSER_NO_GPU ? ["--disable-gpu"] : []), "about:blank",
], { detached: true });
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

async function run() {
  const address = await new Promise((found, failed) => {
    let log = "";
    browser.stderr.on("data", (text) => {
      log += text;
      const match = /DevTools listening on (ws:\S+)/.exec(log);
      if (match) found(match[1]);
    });
    browser.on("error", failed);
    browser.on("exit", () => failed(new Error(`Browser beendet: ${log}`)));
    setTimeout(() => failed(new Error(`Browser antwortet nicht: ${log}`)), 20_000).unref();
  });
  const pages = await (await fetch(`http://${new URL(address).host}/json`)).json();
  const socket = new WebSocket(pages.find((p) => p.type === "page").webSocketDebuggerUrl);
  await new Promise((done, failed) => Object.assign(socket, { onopen: done, onerror: failed }));
  const waiting = new Map();
  let next = 1;
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) waiting.get(message.id)(message);
    else if (message.method === "Runtime.exceptionThrown") console.log("Fehler:", message.params.exceptionDetails.exception?.description);
    else if (message.method === "Runtime.consoleAPICalled") console.log("Konsole:", ...message.params.args.map((a) => a.value ?? a.description));
  };
  const call = (method, params = {}) => new Promise((done) => {
    waiting.set(next, (message) => done(message.result));
    socket.send(JSON.stringify({ id: next++, method, params }));
  });
  const value = async (expression) => (await call("Runtime.evaluate", { expression, returnByValue: true })).result.value;

  await call("Runtime.enable");
  await call("Page.enable");
  await call("Page.navigate", { url });
  const reports = [];
  const heard = (report) => report.sounds.filter((s) => s.heard).map((s) => s.name).join(",");
  let before = "";
  // Counts from the first picture, which may take a while.
  for (let waited = 0; reports.length < Number(seconds) && waited < 60; waited++) {
    await sleep(1000);
    const report = await value("window.nativecast ? JSON.stringify(window.nativecast) : ''");
    if (report && JSON.parse(report).fps) reports.push(JSON.parse(report));
    if (report) console.log(report);
    if (button && !before && reports.length >= seconds / 2) {
      before = heard(reports.at(-1));
      await value(`[...document.querySelectorAll("#sounds button")].find((b) => b.textContent.includes(${JSON.stringify(button)})).click()`);
    }
  }
  const picture = await call("Page.captureScreenshot", { format: "png" });
  writeFileSync(screenshot, Buffer.from(picture.data, "base64"));
  if (!reports.length) {
    console.log("Kein Bild:", await value("document.getElementById('text')?.textContent"));
    return {};
  }
  // The first seconds still catch up.
  const rates = reports.slice(3).map((r) => r.fps).sort((a, b) => a - b);
  return {
    path: reports.at(-1).path, fps: rates[Math.floor(rates.length / 2)] ?? 0,
    peak: Math.max(...reports.map((r) => r.peak ?? 0)), audioPackets: reports.at(-1).audioPackets,
    before, after: heard(reports.at(-1)), lastPeak: reports.at(-1).peak,
  };
}

let result = {};
try {
  result = await run();
} catch (e) {
  console.log(e);
}
const gone = new Promise((done) => browser.once("exit", done));
try {
  process.kill(-browser.pid);
  await Promise.race([gone, sleep(3000)]);
  // Helpers may still be writing.
  rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
} catch (e) {
  console.log("Aufräumen:", e.message);
}
console.log(JSON.stringify(result));
process.exit();
