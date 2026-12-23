import { Client } from "./index.js";
import type {
  AssembledTransaction,
  MethodOptions,
} from "@stellar/stellar-sdk/contract";
import type { i128 } from "@stellar/stellar-sdk/contract";

// Re-export BetSide from the generated client for convenience
import type { BetSide } from "./index.js";

// ─── Typed Exceptions ──────────────────────────────────────────

export class XelmaError extends Error {
  constructor(
    message: string,
    public readonly code?: number,
    public readonly variant?: string,
  ) {
    super(message);
    this.name = "XelmaError";
  }
}

export class InsufficientBalanceError extends XelmaError {
  constructor() {
    super("User has insufficient vXLM balance to place a bet", 9, "InsufficientBalance");
    this.name = "InsufficientBalanceError";
  }
}

export class NoActiveRoundError extends XelmaError {
  constructor() {
    super("No active round is available for betting", 7, "NoActiveRound");
    this.name = "NoActiveRoundError";
  }
}

export class ContractPausedError extends XelmaError {
  constructor() {
    super("Contract is currently paused — no betting allowed", 22, "ContractPaused");
    this.name = "ContractPausedError";
  }
}

export class AlreadyBetError extends XelmaError {
  constructor() {
    super("User has already placed a bet in the current round", 10, "AlreadyBet");
    this.name = "AlreadyBetError";
  }
}

export class StakeExceedsMaxError extends XelmaError {
  constructor() {
    super("Bet amount exceeds the configured maximum stake", 28, "StakeExceedsMax");
    this.name = "StakeExceedsMaxError";
  }
}

export class ExposureCapExceededError extends XelmaError {
  constructor() {
    super("User's cumulative exposure in this round exceeds the configured cap", 29, "ExposureCapExceeded");
    this.name = "ExposureCapExceededError";
  }
}

export class NoRoundTemplateError extends XelmaError {
  constructor() {
    super("No round template configured", 65, "NoRoundTemplate");
    this.name = "NoRoundTemplateError";
  }
}

export class AccessDeniedError extends XelmaError {
  constructor() {
    super(
      "Participant is blocked by the active access-control policy",
      79,
      "AccessDenied",
    );
    this.name = "AccessDeniedError";
  }
}

// ─── Error Mapping ─────────────────────────────────────────────

const ERROR_CODE_TO_CLASS: Record<number, new () => XelmaError> = {
  7: NoActiveRoundError,
  9: InsufficientBalanceError,
  10: AlreadyBetError,
  22: ContractPausedError,
  28: StakeExceedsMaxError,
  29: ExposureCapExceededError,
  65: NoRoundTemplateError,
  79: AccessDeniedError,
};

/**
 * Wraps an unknown error thrown from a Soroban RPC call into a typed
 * `XelmaError` subclass when the error contains a recognized contract
 * error code.  Unrecognized / non-contract errors pass through unchanged.
 */
export function wrapContractError(err: unknown): Error {
  if (err instanceof XelmaError) return err;

  let code: number | undefined;

  if (err && typeof err === "object") {
    if ("code" in err && typeof (err as Record<string, unknown>).code === "number") {
      code = (err as Record<string, number>).code;
    }
    if (code === undefined && "message" in err) {
      const msg = String((err as Record<string, unknown>).message);
      // Soroban surfaces contract failures either as the human-readable
      // "contract error code 79" or as the raw host error
      // "HostError: Error(Contract, #79)". Both must map to the typed class.
      const match =
        msg.match(/contract error code\s*#?(\d+)/i) ??
        msg.match(/Error\(Contract,\s*#(\d+)\)/i);
      if (match) code = parseInt(match[1], 10);
    }
  }

  if (code !== undefined && ERROR_CODE_TO_CLASS[code]) {
    return new (ERROR_CODE_TO_CLASS[code])();
  }

  return err instanceof Error ? err : new Error(String(err));
}

// ─── Mint Helper ───────────────────────────────────────────────

export interface MintResult {
  minted: boolean;
  balance: i128;
}

/**
 * Checks a user's vXLM balance and mints the initial 1000 vXLM if the
 * balance is zero.  The contract enforces one-time mint per user.
 *
 * @example
 * const { minted, balance } = await mintIfNeeded(client, "GABCDEF123...")
 * if (minted) console.log(`Minted initial tokens. New balance: ${balance}`)
 */
export async function mintIfNeeded(
  client: Client,
  user: string,
  options?: MethodOptions,
): Promise<MintResult> {
  const { result: balance } = await client.balance({ user }, options);

  if (BigInt(balance) > 0n) {
    return { minted: false, balance };
  }

  await client.mint_initial({ user }, options).then((tx) => tx.signAndSend());

  const { result: newBalance } = await client.balance({ user }, options);
  return { minted: true, balance: newBalance };
}

// ─── Bet Helper ────────────────────────────────────────────────

export interface PlaceBetParams {
  user: string;
  amount: i128;
  side: BetSide;
}

/**
 * Places a bet with pre-flight validation:
 *   1. Contract is not paused
 *   2. An active round exists
 *   3. User has sufficient vXLM balance
 *
 * Throws typed `XelmaError` subclasses for known failure modes so
 * integrators can handle errors by type rather than parsing raw codes.
 *
 * @example
 * import { placeBetChecked } from "@xelma/bindings/helpers"
 *
 * await placeBetChecked(client, {
 *   user: "GABCDEF123...",
 *   amount: 500_000_000n,  // 50 vXLM (7-digit precision)
 *   side: { tag: "Up", values: undefined },
 * })
 */
export async function placeBetChecked(
  client: Client,
  params: PlaceBetParams,
  options?: MethodOptions,
) {
  const { user, amount, side } = params;

  const { result: paused } = await client.is_paused(options);
  if (paused) throw new ContractPausedError();

  const { result: activeRound } = await client.get_active_round(options);
  if (!activeRound) throw new NoActiveRoundError();

  const { result: balance } = await client.balance({ user }, options);
  if (BigInt(balance) < BigInt(amount)) throw new InsufficientBalanceError();

  const betTx = await client.place_bet({ user, amount, side }, options);
  try {
    return await betTx.signAndSend();
  } catch (err) {
    throw wrapContractError(err);
  }
}

// ─── Claim Helper ──────────────────────────────────────────────

export interface ClaimResult {
  claimed: boolean;
  amount?: i128;
}

/**
 * Checks for pending winnings and automatically claims them if the
 * balance is greater than zero.
 *
 * @example
 * const { claimed, amount } = await claimIfPending(client, "GABCDEF123...")
 * if (claimed) console.log(`Claimed ${amount} vXLM`)
 */
export async function claimIfPending(
  client: Client,
  user: string,
  options?: MethodOptions,
): Promise<ClaimResult> {
  const { result: pending } = await client.get_pending_winnings({ user }, options);

  if (BigInt(pending) > 0n) {
    const claimTx = await client.claim_winnings({ user }, options);
    await claimTx.signAndSend();
    return { claimed: true, amount: pending };
  }

  return { claimed: false };
}

// ─── Simulate Helper ───────────────────────────────────────────

export interface SimulateBetResult {
  simulated: boolean;
  minResourceFee?: string;
  error?: Error;
}

/**
 * Simulates placing a bet without broadcasting to inspect expected outcome,
 * resource fee estimation, and decode any contract errors.
 *
 * @example
 * const { simulated, minResourceFee, error } = await simulateBet(client, {
 *   user: "GABCDEF123...",
 *   amount: 500_000_000n,
 *   side: { tag: "Up", values: undefined },
 * })
 */
export async function simulateBet(
  client: Client,
  params: PlaceBetParams,
  options?: MethodOptions,
): Promise<SimulateBetResult> {
  try {
    const betTx = await client.place_bet(params, options);
    const simulatedTx = await betTx.simulate();
    return {
      simulated: true,
      minResourceFee: (simulatedTx as any).minResourceFee,
    };
  } catch (err) {
    return {
      simulated: false,
      error: wrapContractError(err),
    };
  }
}

// ─── Access Policy Preflight (#841) ────────────────────────────

/** Mirrors the contract's `AccessState` (`#[repr(u32)]`: Open=0, Allowlisted=1, Denylisted=2). */
export type AccessStateName = "Open" | "Allowlisted" | "Denylisted";

export interface AccessPolicy {
  allowlistMode: boolean;
  state: AccessStateName;
  /** Whether `place_bet` / precision entrypoints would pass `_enforce_access_control`. */
  canBet: boolean;
}

const ACCESS_STATES: readonly AccessStateName[] = ["Open", "Allowlisted", "Denylisted"];

/**
 * Decodes the `(bool, AccessState)` tuple returned by `get_access_policy`
 * so wallets can preflight a bet without broadcasting.
 *
 * Mirrors the on-chain gate: denylisted is always blocked (it wins over the
 * allowlist), and in allowlist mode only allowlisted addresses may bet.
 *
 * @example
 * const tx = await client.get_access_policy({ user });
 * const { canBet } = decodeAccessPolicy(tx.result as [boolean, number]);
 */
export function decodeAccessPolicy(
  raw: readonly [boolean, number | AccessStateName | { tag: AccessStateName }],
): AccessPolicy {
  const [allowlistMode, rawState] = raw;
  const state =
    typeof rawState === "number"
      ? ACCESS_STATES[rawState]
      : typeof rawState === "string"
        ? rawState
        : rawState?.tag;
  if (!state || !ACCESS_STATES.includes(state)) {
    throw new XelmaError(`Unknown AccessState: ${JSON.stringify(rawState)}`);
  }
  const canBet = state !== "Denylisted" && (!allowlistMode || state === "Allowlisted");
  return { allowlistMode, state, canBet };
}

/**
 * Preflights an access-gated entrypoint and throws instead of returning a flag.
 *
 * The on-chain `_enforce_access_control` gate guards the entrypoints that spend
 * new value: `place_bet`, `place_precision_bet`, `commit_prediction`,
 * `reveal_prediction`, `cash_out_early` and `mint_initial`. Wallets that want
 * the denial to surface as the contract's own error — `AccessDenied`, contract
 * error code 79 — can call this with `get_access_policy`'s result before
 * simulating the transaction.
 *
 * Settlement payouts are deliberately out of scope: `claim_winnings` and
 * `claim_many` are not access-gated (a denylist must never freeze a user's
 * existing balance), so do not run this on the claim paths.
 *
 * @example
 * const policy = await client.get_access_policy({ user });
 * assertAccessGranted(policy.result as [boolean, number]); // throws AccessDeniedError
 * const tx = await client.cash_out_early({ user });
 *
 * @throws {AccessDeniedError} when the policy would reject the call (code 79)
 */
export function assertAccessGranted(
  raw: readonly [boolean, number | AccessStateName | { tag: AccessStateName }],
): AccessPolicy {
  const policy = decodeAccessPolicy(raw);
  if (!policy.canBet) throw new AccessDeniedError();
  return policy;
}
