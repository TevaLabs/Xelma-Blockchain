import { describe, it, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { RoundPhase } from '../src/index.js';
import { ROUND_PHASE_LABELS, roundPhaseLabel, XelmaError } from '../src/helpers.js';

// Numeric enum members only (TS emits reverse-mapping keys for numeric enums).
const variants = Object.entries(RoundPhase).filter(
  (entry): entry is [string, RoundPhase] => typeof entry[1] === 'number',
);

describe('roundPhaseLabel (#1002)', () => {
  it('maps every RoundPhase variant to its display string', () => {
    expect(roundPhaseLabel(RoundPhase.Betting)).toBe('Betting');
    expect(roundPhaseLabel(RoundPhase.Running)).toBe('Running');
    expect(roundPhaseLabel(RoundPhase.Resolvable)).toBe('Resolvable');
  });

  it('is exhaustive: every enum variant has a non-empty, unique label', () => {
    expect(variants.length).toBeGreaterThan(0);
    const labels = variants.map(([, value]) => roundPhaseLabel(value));
    for (const label of labels) expect(label.length).toBeGreaterThan(0);
    expect(new Set(labels).size).toBe(variants.length);
    expect(Object.keys(ROUND_PHASE_LABELS).length).toBe(variants.length);
  });

  it('labels match the variant names', () => {
    for (const [name, value] of variants) expect(roundPhaseLabel(value)).toBe(name);
  });

  it('accepts raw contract u32 values', () => {
    expect(roundPhaseLabel(1)).toBe('Betting');
    expect(roundPhaseLabel(2)).toBe('Running');
    expect(roundPhaseLabel(3)).toBe('Resolvable');
  });

  it('rejects unknown values', () => {
    expect(() => roundPhaseLabel(0)).toThrow(XelmaError);
    expect(() => roundPhaseLabel(4)).toThrow(XelmaError);
    expect(() => roundPhaseLabel(-1)).toThrow(XelmaError);
  });

  it('label map is frozen', () => {
    expect(Object.isFrozen(ROUND_PHASE_LABELS)).toBe(true);
  });

  it('stays in sync with the contract enum', () => {
    const typesRs = resolve(fileURLToPath(new URL('.', import.meta.url)), '../../contracts/src/types.rs');
    if (!existsSync(typesRs)) return; // bindings packaged without the contract sources
    const src = readFileSync(typesRs, 'utf8');
    const body = /pub enum RoundPhase\s*\{([^}]*)\}/.exec(src)?.[1] ?? '';
    const rust = [...body.matchAll(/(\w+)\s*=\s*(\d+)/g)].map(([, n, v]) => [n, Number(v)]);
    expect(rust.sort()).toEqual(variants.map(([n, v]) => [n, v]).sort());
  });
});
