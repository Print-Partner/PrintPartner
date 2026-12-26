import { appendFileSync } from "node:fs";
import { basename } from "node:path";
import process from "node:process";

const script = basename(process.argv[1]);
if (script.endsWith(".browser.mjs")) {
  const start = Date.now();
  process.on("exit", (code) => {
    const line = { script, start, finish: Date.now(), code };
    appendFileSync(process.env.RESULT_FILE, JSON.stringify(line) + "\n");
  });
}
