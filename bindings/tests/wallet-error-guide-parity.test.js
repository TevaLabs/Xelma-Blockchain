import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";
import { describe, it, expect } from "vitest";

// Keeps docs/WALLET_ERROR_GUIDE.md in sync with ContractError (Issue #875).

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const errorsPath = path.resolve(__dirname, "../../contracts/src/errors.rs");
const guidePath = path.resolve(__dirname, "../../docs/WALLET_ERROR_GUIDE.md");

const rustVariants = [];
for (const line of fs.readFileSync(errorsPath, "utf8").split("\n")) {
  const m = line.match(/^\s*(\w+)\s*=\s*(\d+),?\s*$/);
  if (m) rustVariants.push({ name: m[1], code: parseInt(m[2], 10) });
}

const guideRows = [];
for (const line of fs.readFileSync(guidePath, "utf8").split("\n")) {
  const m = line.match(
    /^\|\s*`0x([0-9a-fA-F]+)`\s*\|\s*(\d+)\s*\|\s*(\w+)\s*\|\s*([^|]+?)\s*\|\s*"([^"]+)"\s*\|\s*$/
  );
  if (m) {
    guideRows.push({
      hex: parseInt(m[1], 16),
      code: parseInt(m[2], 10),
      name: m[3],
      meaning: m[4],
      message: m[5],
    });
  }
}

describe("WALLET_ERROR_GUIDE.md parity with errors.rs", () => {
  it("parses the Rust enum and the guide table", () => {
    expect(rustVariants.length).toBeGreaterThan(0);
    expect(guideRows.length).toBeGreaterThan(0);
  });

  it("lists every ContractError variant exactly once, with the same code and name", () => {
    const expected = [...rustVariants]
      .sort((a, b) => a.code - b.code)
      .map(({ code, name }) => ({ code, name }));
    const actual = guideRows.map(({ code, name }) => ({ code, name }));
    expect(actual).toEqual(expected);
  });

  it("keeps the hex column equal to the decimal code", () => {
    for (const row of guideRows) {
      expect(row.hex, `row ${row.name}`).toBe(row.code);
    }
  });

  it("gives every row a meaning and a consumer-facing message", () => {
    for (const row of guideRows) {
      expect(row.meaning.length, `meaning for ${row.name}`).toBeGreaterThan(0);
      expect(row.message.length, `message for ${row.name}`).toBeGreaterThan(0);
    }
  });
});
