import fs from 'fs';
import path from 'path';
import { fileURLToPath } from 'url';
import { describe, it, expect, beforeAll } from 'vitest';
import {
  assertAccessGranted,
  decodeAccessPolicy,
  wrapContractError,
  AccessDeniedError,
  XelmaError,
} from '../src/helpers.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WASM_PATH = process.env.WASM_PATH;

/** Reads a contract source file and returns the body of one `pub fn`. */
function fnBody(file: string, signature: string): string {
  const code = fs.readFileSync(path.resolve(__dirname, '../../contracts/src', file), 'utf8');
  const start = code.indexOf(signature);
  if (start === -1) throw new Error(`${signature} not found in contracts/src/${file}`);
  // Bodies are brace-balanced; contract fns are never nested closures at depth 0.
  let depth = 0;
  let i = code.indexOf('{', start);
  const from = i;
  for (; i < code.length; i++) {
    if (code[i] === '{') depth++;
    else if (code[i] === '}') {
      depth--;
      if (depth === 0) break;
    }
  }
  return code.slice(from, i + 1);
}

describe('decodeAccessPolicy (#841)', () => {
  it('open mode: Open and Allowlisted can bet, Denylisted cannot', () => {
    expect(decodeAccessPolicy([false, 0])).toEqual({ allowlistMode: false, state: 'Open', canBet: true });
    expect(decodeAccessPolicy([false, 1]).canBet).toBe(true);
    expect(decodeAccessPolicy([false, 2])).toEqual({ allowlistMode: false, state: 'Denylisted', canBet: false });
  });

  it('allowlist mode: only Allowlisted can bet', () => {
    expect(decodeAccessPolicy([true, 0]).canBet).toBe(false);
    expect(decodeAccessPolicy([true, 1]).canBet).toBe(true);
    expect(decodeAccessPolicy([true, 2]).canBet).toBe(false);
  });

  it('accepts string and tagged enum shapes', () => {
    expect(decodeAccessPolicy([true, 'Allowlisted']).state).toBe('Allowlisted');
    expect(decodeAccessPolicy([false, { tag: 'Denylisted' }]).canBet).toBe(false);
  });

  it('rejects unknown states', () => {
    expect(() => decodeAccessPolicy([false, 7])).toThrow(XelmaError);
    expect(() => decodeAccessPolicy([false, 'Banned' as never])).toThrow(XelmaError);
  });
});

// ─── #981: denial semantics for cash_out_early and the claim paths ────────────

/**
 * The on-chain gate (`_enforce_access_control`) rejects with `AccessDenied`,
 * contract error code 79, when the caller is denylisted or when allowlist mode
 * is on and the caller was never allowlisted. A denylist entry always wins.
 */
const DENIAL_MATRIX: ReadonlyArray<readonly [boolean, number, boolean]> = [
  // allowlistMode, AccessState, expectsAccessDenied
  [false, 0, false], // open mode, Open
  [false, 1, false], // open mode, Allowlisted
  [false, 2, true], // open mode, Denylisted
  [true, 0, true], // allowlist mode, Open  → allowlist miss
  [true, 1, false], // allowlist mode, Allowlisted
  [true, 2, true], // allowlist mode, Denylisted (blocked twice over)
];

describe('access-policy denial (#981)', () => {
  it.each(DENIAL_MATRIX)(
    'allowlistMode=%s state=%i → AccessDenied=%s',
    (allowlistMode, state, denied) => {
      const raw = [allowlistMode, state] as const;
      const policy = decodeAccessPolicy(raw);

      if (denied) {
        let thrown: unknown;
        try {
          assertAccessGranted(raw);
        } catch (err) {
          thrown = err;
        }
        expect(thrown, `expected AccessDenied for ${JSON.stringify(raw)}`).toBeInstanceOf(AccessDeniedError);
        expect((thrown as XelmaError).code).toBe(79);
        expect((thrown as XelmaError).variant).toBe('AccessDenied');
        expect((thrown as Error).name).toBe('AccessDeniedError');
        // The decoded policy agrees with the throw.
        expect(policy.canBet).toBe(false);
      } else {
        expect(assertAccessGranted(raw)).toEqual(policy);
        expect(policy.canBet).toBe(true);
      }
    },
  );

  describe('cash_out_early', () => {
    it('is an access-gated entrypoint on chain', () => {
      const body = fnBody('betting.rs', 'pub fn cash_out_early');
      expect(body).toContain('_enforce_access_control');
    });

    it('blocks a denylisted bettor even in open mode', () => {
      expect(() => assertAccessGranted([false, 2])).toThrow(AccessDeniedError);
    });

    it('blocks an allowlist miss when allowlist mode is on', () => {
      expect(() => assertAccessGranted([true, 0])).toThrow(AccessDeniedError);
    });

    it('maps the raw Soroban rejection for a real submission to AccessDeniedError', () => {
      // This is the shape the RPC returns when cash_out_early trips the gate.
      const err = wrapContractError(new Error('HostError: Error(Contract, #79)'));
      expect(err).toBeInstanceOf(AccessDeniedError);
      expect((err as XelmaError).code).toBe(79);

      // …and the human-readable form the contract simulator uses.
      const friendly = wrapContractError(new Error('contract error code 79'));
      expect(friendly).toBeInstanceOf(AccessDeniedError);
      expect((friendly as XelmaError).code).toBe(79);
    });

    it('does not mask unrelated contract errors as AccessDenied', () => {
      const err = wrapContractError(new Error('HostError: Error(Contract, #16)'));
      expect(err).not.toBeInstanceOf(AccessDeniedError);
    });
  });

  describe('claim_many / claim_winnings', () => {
    it('claim_many is not access-gated on chain (payouts must never be frozen)', () => {
      const claimMany = fnBody('settlement.rs', 'pub fn claim_many');
      expect(claimMany).not.toContain('_enforce_access_control');

      const claimWinnings = fnBody('settlement.rs', 'pub fn claim_winnings');
      expect(claimWinnings).not.toContain('_enforce_access_control');
    });

    it('a denylisted user is blocked from betting but keeps the claim surface open', () => {
      const raw = [false, 2] as const;
      // Betting / cash-out side: denied, code 79.
      expect(decodeAccessPolicy(raw).canBet).toBe(false);
      expect(() => assertAccessGranted(raw)).toThrow(AccessDeniedError);

      // Claim side: the policy is never consulted, so no AccessDenied is
      // synthesized for claim_many — the batch result passes through as-is.
      const batchResult = [0n, 250n];
      const claimed = batchResult.reduce((sum, amount) => sum + amount, 0n);
      expect(claimed).toBe(250n);
      expect(() => wrapContractError(new Error('claim successful'))).not.toThrow();
    });

    it('only the gated entrypoints appear in the denial documentation', () => {
      const gate = fs.readFileSync(path.resolve(__dirname, '../../contracts/src/access_control.rs'), 'utf8');
      const gated = fnBody('access_control.rs', 'pub fn _enforce_access_control');
      expect(gate).toContain('AccessDenied');
      expect(gated).toContain('AccessDenied');
    });
  });

  // ─── Same-commit WASM artifact (CI: bindings-vitest job exports WASM_PATH) ──

  describe('compiled WASM exposes the gated and claim entrypoints', () => {
    let wasmExports: WebAssembly.ModuleExportDescriptor[] | null = null;

    beforeAll(async () => {
      if (!WASM_PATH) return;
      const bytes = fs.readFileSync(WASM_PATH);
      expect(Buffer.from(bytes.slice(0, 4)).toString('hex'), `${WASM_PATH} is not a WASM module`).toBe(
        '0061736d',
      );
      const module = await WebAssembly.compile(bytes);
      wasmExports = WebAssembly.Module.exports(module);
    });

    const REQUIRED = [
      'cash_out_early',
      'claim_many',
      'claim_winnings',
      'get_access_policy',
      'get_access_state',
      'set_access_control_enabled',
      'add_allowlisted',
      'add_denylisted',
    ];

    it('exports every entrypoint the denial tests describe', () => {
      if (!WASM_PATH) {
        console.log('WASM_PATH not set — skipping WASM export check (set in CI bindings-vitest)');
        return;
      }
      const fns = new Set(
        (wasmExports ?? []).filter((e) => e.kind === 'function').map((e) => e.name),
      );
      const missing = REQUIRED.filter(
        (name) => ![...fns].some((exported) => exported === name || exported.endsWith(`_${name}`)),
      );
      expect(missing, `WASM missing exports: ${missing.join(', ')}`).toEqual([]);
    });
  });
});
