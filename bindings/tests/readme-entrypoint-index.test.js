import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";
import { describe, it, expect } from "vitest";

// Keeps the README "Contract Functions" index in sync with the public
// entrypoints of VirtualTokenContract (Issue #874). Parses the contract the
// same way bindings/src/parity.js does.

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const contractPath = path.resolve(__dirname, "../../contracts/src/contract.rs");
const readmePath = path.resolve(__dirname, "../../README.md");

const contractCode = fs.readFileSync(contractPath, "utf8");
const readme = fs.readFileSync(readmePath, "utf8");

const contractFns = [];
const implBlock = contractCode.split("impl VirtualTokenContract")[1] ?? "";
for (const line of implBlock.split("\n")) {
  const m = line.match(/^\s*pub\s+fn\s+([a-zA-Z0-9_]+)\s*\(/);
  if (m && !/^\s*pub\(crate\)\s+fn/.test(line)) contractFns.push(m[1]);
}

const start = readme.indexOf("## 📊 Contract Functions");
const end = readme.indexOf("\n## ", start + 1);
const section = start === -1 ? "" : readme.slice(start, end === -1 ? undefined : end);

const indexed = [];
for (const line of section.split("\n")) {
  const m = line.match(/^\|\s*`([a-zA-Z0-9_]+)`\s*\|/);
  if (m) indexed.push(m[1]);
}

describe("README entrypoint index parity with contract.rs", () => {
  it("finds the contract entrypoints and the README index", () => {
    expect(contractFns.length).toBeGreaterThan(0);
    expect(section).not.toBe("");
    expect(indexed.length).toBeGreaterThan(0);
  });

  it("lists every public entrypoint", () => {
    const missing = contractFns.filter(fn => !indexed.includes(fn));
    expect(missing).toEqual([]);
  });

  it("lists no entrypoint the contract does not export", () => {
    const extra = indexed.filter(fn => !contractFns.includes(fn));
    expect(extra).toEqual([]);
  });

  it("lists each entrypoint once", () => {
    const dupes = indexed.filter((fn, i) => indexed.indexOf(fn) !== i);
    expect(dupes).toEqual([]);
  });

  it("states the correct total", () => {
    expect(section).toContain(`(${contractFns.length} in total)`);
  });
});
