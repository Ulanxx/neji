import { describe, expect, it } from "vitest";
import { formatTokens, formatUsd, isAvoidableMiss, isStabilizable } from "./types";

describe("Neji frontend helpers", () => {
  it("classifies avoidable vs non-bug cache statuses strictly", () => {
    expect(isAvoidableMiss("cold_start")).toBe(false);
    expect(isAvoidableMiss("miss_ttl_expired")).toBe(false);
    expect(isAvoidableMiss("miss_upstream_evicted")).toBe(false);
    expect(isAvoidableMiss("miss_dynamic_token")).toBe(true);
    expect(isAvoidableMiss("miss_partial_breakpoint")).toBe(true);

    expect(isStabilizable("miss_key_or_tool_order")).toBe(true);
    expect(isStabilizable("miss_missing_breakpoint")).toBe(true);
    expect(isStabilizable("miss_dynamic_token")).toBe(false);
  });

  it("formats USD and Unpriced values cleanly", () => {
    expect(formatUsd(null)).toBe("Unpriced");
    expect(formatUsd(0)).toBe("$0.00");
    expect(formatUsd(0.0345)).toBe("$0.0345");
    expect(formatUsd(12.345)).toBe("$12.35");
    expect(formatTokens(38400)).toBe("38.4k");
  });
});
