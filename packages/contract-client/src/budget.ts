/**
 * Automatic gas-budget profiling for simulated Soroban transactions.
 *
 * Soroban meters every invocation against two per-transaction ceilings: CPU
 * instructions and host memory. A transaction that fits comfortably on testnet
 * can still be rejected once real payloads grow, and the failure surfaces as an
 * opaque `resource limit exceeded` RPC error at submission time. These helpers
 * read the resource usage a simulation already reports and turn it into a
 * utilization figure plus an actionable warning, so callers learn about tight
 * budgets while they are still simulating.
 *
 * The limits mirror the Protocol 22 mainnet values documented in
 * `docs/gas-benchmarks.md` and asserted by the contract's gas-benchmark tests.
 *
 * @example
 * ```ts
 * const sim = await server.simulateTransaction(tx);
 * const profile = profileSimulationBudget(sim); // logs a warning past 80%
 * if (profile.overLimit) {
 *   throw new Error(formatBudgetProfile(profile));
 * }
 * ```
 *
 * @packageDocumentation
 */

/**
 * Stellar mainnet per-transaction CPU instruction limit (Protocol 22).
 *
 * @see {@link https://developers.stellar.org/docs/networks/resource-limits-fees}
 */
export const TX_MAX_CPU_INSTRUCTIONS = 100_000_000;

/** Stellar mainnet per-transaction memory limit (Protocol 22): 40 MiB. */
export const TX_MAX_MEMORY_BYTES = 41_943_040;

/**
 * Default share of a resource limit at which {@link profileSimulationBudget}
 * starts warning.
 */
export const DEFAULT_BUDGET_WARN_RATIO = 0.8;

/**
 * Where the profiled resource numbers came from.
 *
 * - `cost`: the `cost` object of the simulation response, which reports both
 *   CPU instructions and host memory bytes.
 * - `transactionData`: the `SorobanResources` the simulation attached to the
 *   transaction. Newer RPC releases omit `cost`; this path still yields CPU
 *   instructions, but host memory is not part of `SorobanResources` and is
 *   therefore reported as unavailable.
 */
export type BudgetSource = "cost" | "transactionData";

/** CPU instruction and host memory usage reported by a simulation. */
export interface SimulationCost {
  /** CPU instructions metered by the host. */
  cpuInstructions: number;
  /** Host memory bytes allocated by the invocation. */
  memoryBytes: number;
}

/** Usage of a single metered resource measured against its limit. */
export interface BudgetResourceUsage {
  /** Units consumed, or `null` when the simulation did not report them. */
  used: number | null;
  /** Ceiling the usage is measured against. */
  limit: number;
  /** `used / limit`, or `null` when {@link BudgetResourceUsage.used} is null. */
  utilization: number | null;
  /** True when utilization is at or above the configured warn ratio. */
  nearLimit: boolean;
  /** True when usage is strictly above the limit. */
  overLimit: boolean;
}

/** Result of profiling one simulation response. */
export interface TransactionBudgetProfile {
  /** CPU instruction usage. */
  cpuInstructions: BudgetResourceUsage;
  /** Host memory usage. */
  memoryBytes: BudgetResourceUsage;
  /** Origin of the numbers, or `null` when nothing could be read. */
  source: BudgetSource | null;
  /** Warn threshold applied, as a fraction of each limit. */
  warnRatio: number;
  /** Human-readable warnings, one per resource at or above the threshold. */
  warnings: string[];
  /** True when any profiled resource reached the warn threshold. */
  nearLimit: boolean;
  /** True when any profiled resource exceeded its limit. */
  overLimit: boolean;
}

/** Minimal sink for budget warnings; `console` satisfies it. */
export interface BudgetLogger {
  /** Receives one fully formatted warning message per over-threshold resource. */
  warn(message: string): void;
}

/** Options for {@link profileSimulationBudget}. */
export interface ProfileBudgetOptions {
  /**
   * Fraction of a limit at or above which a warning is emitted, in `(0, 1]`.
   * Defaults to {@link DEFAULT_BUDGET_WARN_RATIO}.
   */
  warnRatio?: number;
  /** CPU ceiling override; defaults to {@link TX_MAX_CPU_INSTRUCTIONS}. */
  cpuInstructionLimit?: number;
  /** Memory ceiling override; defaults to {@link TX_MAX_MEMORY_BYTES}. */
  memoryByteLimit?: number;
  /**
   * Sink for warnings. Defaults to the global `console`; pass `null` to collect
   * warnings in the returned profile without logging them.
   */
  logger?: BudgetLogger | null;
}

/**
 * Converts an RPC-reported resource count to a number.
 *
 * Soroban RPC encodes these as decimal strings, but hand-built mocks and some
 * transports use numbers, so both are accepted. Anything that is not a
 * non-negative safe integer is rejected rather than silently coerced.
 *
 * @param value - Raw field from the simulation response.
 * @returns The parsed count, or `null` when the value is unusable.
 */
function toResourceCount(value: unknown): number | null {
  let parsed: number;
  if (typeof value === "string") {
    if (!/^\d+$/.test(value.trim())) {
      return null;
    }
    parsed = Number(value.trim());
  } else if (typeof value === "number") {
    parsed = value;
  } else if (typeof value === "bigint") {
    parsed = Number(value);
  } else {
    return null;
  }
  if (!Number.isSafeInteger(parsed) || parsed < 0) {
    return null;
  }
  return parsed;
}

/**
 * Reads the `cost` object of a Soroban simulation response.
 *
 * @param response - Simulation response, raw or SDK-parsed. Unknown shapes are
 *   tolerated and simply yield `null`.
 * @returns CPU instructions and memory bytes, or `null` when the response has
 *   no usable `cost` object.
 */
export function parseSimulationCost(response: unknown): SimulationCost | null {
  if (typeof response !== "object" || response === null) {
    return null;
  }
  const cost = (response as { cost?: unknown }).cost;
  if (typeof cost !== "object" || cost === null) {
    return null;
  }
  const cpuInstructions = toResourceCount(
    (cost as { cpuInsns?: unknown }).cpuInsns
  );
  const memoryBytes = toResourceCount((cost as { memBytes?: unknown }).memBytes);
  if (cpuInstructions === null || memoryBytes === null) {
    return null;
  }
  return { cpuInstructions, memoryBytes };
}

/**
 * Reads the CPU instruction count from the `SorobanResources` a simulation
 * attached to the transaction.
 *
 * Used when the RPC server omits `cost`. Both the SDK's `SorobanDataBuilder`
 * (which exposes `build()`) and a bare `SorobanTransactionData` are accepted.
 *
 * @param response - Simulation response, raw or SDK-parsed.
 * @returns CPU instructions, or `null` when they cannot be read.
 */
function parseTransactionDataInstructions(response: unknown): number | null {
  if (typeof response !== "object" || response === null) {
    return null;
  }
  const data = (response as { transactionData?: unknown }).transactionData;
  if (typeof data !== "object" || data === null) {
    return null;
  }
  try {
    const built =
      typeof (data as { build?: unknown }).build === "function"
        ? (data as { build: () => unknown }).build()
        : data;
    if (typeof built !== "object" || built === null) {
      return null;
    }
    const resources = (built as { resources?: unknown }).resources;
    const resolved =
      typeof resources === "function"
        ? (resources as () => unknown).call(built)
        : resources;
    if (typeof resolved !== "object" || resolved === null) {
      return null;
    }
    const instructions = (resolved as { instructions?: unknown }).instructions;
    return toResourceCount(
      typeof instructions === "function"
        ? (instructions as () => unknown).call(resolved)
        : instructions
    );
  } catch {
    // A transport or SDK shape we do not recognize is reported as
    // "unavailable" rather than failing the caller's simulation flow.
    return null;
  }
}

/**
 * Formats a count with thousands separators for log output.
 *
 * @param value - Non-negative integer to format.
 * @returns The value grouped in threes, e.g. `100,000,000`.
 */
function formatCount(value: number): string {
  return value.toLocaleString("en-US");
}

/**
 * Builds the usage record for one resource.
 *
 * @param used - Units consumed, or `null` when unreported.
 * @param limit - Ceiling for the resource.
 * @param warnRatio - Fraction of the limit that triggers `nearLimit`.
 * @returns The populated {@link BudgetResourceUsage}.
 */
function measure(
  used: number | null,
  limit: number,
  warnRatio: number
): BudgetResourceUsage {
  if (used === null) {
    return { used: null, limit, utilization: null, nearLimit: false, overLimit: false };
  }
  const utilization = used / limit;
  return {
    used,
    limit,
    utilization,
    nearLimit: utilization >= warnRatio,
    overLimit: used > limit,
  };
}

/**
 * Validates a resource limit override.
 *
 * @param value - Candidate limit.
 * @param name - Option name, used in the error message.
 * @throws {RangeError} If the limit is not a positive safe integer.
 */
function assertLimit(value: number, name: string): void {
  if (!Number.isSafeInteger(value) || value <= 0) {
    throw new RangeError(`${name} must be a positive integer`);
  }
}

/**
 * Profiles a simulated transaction against the Soroban per-transaction
 * resource limits and warns when it is close to one.
 *
 * Reads the response's `cost` object when present and falls back to the CPU
 * instructions in `transactionData` otherwise, so the profiler keeps working on
 * RPC releases that dropped `cost`. Resources that cannot be read are reported
 * with `used: null` instead of being guessed at, and never trigger a warning.
 *
 * One warning is logged per resource that is at or above `warnRatio`; the same
 * messages are returned in {@link TransactionBudgetProfile.warnings}.
 *
 * @param response - Simulation response from `simulateTransaction`, raw or
 *   SDK-parsed.
 * @param options - Threshold, limit, and logger overrides.
 * @returns Per-resource utilization plus the warnings that were emitted.
 * @throws {RangeError} If `warnRatio` is outside `(0, 1]` or a limit override
 *   is not a positive integer.
 */
export function profileSimulationBudget(
  response: unknown,
  options: ProfileBudgetOptions = {}
): TransactionBudgetProfile {
  const warnRatio = options.warnRatio ?? DEFAULT_BUDGET_WARN_RATIO;
  if (!Number.isFinite(warnRatio) || warnRatio <= 0 || warnRatio > 1) {
    throw new RangeError("warnRatio must be a number in (0, 1]");
  }
  const cpuInstructionLimit = options.cpuInstructionLimit ?? TX_MAX_CPU_INSTRUCTIONS;
  const memoryByteLimit = options.memoryByteLimit ?? TX_MAX_MEMORY_BYTES;
  assertLimit(cpuInstructionLimit, "cpuInstructionLimit");
  assertLimit(memoryByteLimit, "memoryByteLimit");

  const cost = parseSimulationCost(response);
  let source: BudgetSource | null = null;
  let cpuUsed: number | null = null;
  let memoryUsed: number | null = null;
  if (cost !== null) {
    source = "cost";
    cpuUsed = cost.cpuInstructions;
    memoryUsed = cost.memoryBytes;
  } else {
    const instructions = parseTransactionDataInstructions(response);
    if (instructions !== null) {
      source = "transactionData";
      cpuUsed = instructions;
    }
  }

  const cpuInstructions = measure(cpuUsed, cpuInstructionLimit, warnRatio);
  const memoryBytes = measure(memoryUsed, memoryByteLimit, warnRatio);

  const warnings: string[] = [];
  const describe = (
    usage: BudgetResourceUsage,
    label: string,
    unit: string
  ): void => {
    if (usage.used === null || usage.utilization === null || !usage.nearLimit) {
      return;
    }
    const share = (usage.utilization * 100).toFixed(1);
    const verb = usage.overLimit ? "exceeds" : "uses";
    const preposition = usage.overLimit ? "of" : "of the";
    warnings.push(
      `Soroban budget warning: transaction ${verb} ${share}% ${preposition} ` +
        `${label} limit (${formatCount(usage.used)} / ${formatCount(usage.limit)} ${unit}).`
    );
  };
  describe(cpuInstructions, "CPU instruction", "instructions");
  describe(memoryBytes, "host memory", "bytes");

  const logger = options.logger === undefined ? console : options.logger;
  if (logger) {
    for (const warning of warnings) {
      logger.warn(warning);
    }
  }

  return {
    cpuInstructions,
    memoryBytes,
    source,
    warnRatio,
    warnings,
    nearLimit: cpuInstructions.nearLimit || memoryBytes.nearLimit,
    overLimit: cpuInstructions.overLimit || memoryBytes.overLimit,
  };
}

/**
 * Renders a profile as a single human-readable line.
 *
 * @param profile - Profile returned by {@link profileSimulationBudget}.
 * @returns A summary such as
 *   `CPU 85.0% (85,000,000/100,000,000), memory 1.0% (419,430/41,943,040)`.
 */
export function formatBudgetProfile(profile: TransactionBudgetProfile): string {
  const part = (usage: BudgetResourceUsage, label: string): string => {
    if (usage.used === null || usage.utilization === null) {
      return `${label} unavailable`;
    }
    return (
      `${label} ${(usage.utilization * 100).toFixed(1)}% ` +
      `(${formatCount(usage.used)}/${formatCount(usage.limit)})`
    );
  };
  return `${part(profile.cpuInstructions, "CPU")}, ${part(profile.memoryBytes, "memory")}`;
}
