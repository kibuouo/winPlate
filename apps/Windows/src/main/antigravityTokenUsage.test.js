const test = require("node:test");
const assert = require("node:assert/strict");
const { parseAntigravityTokenLines } = require("./antigravityTokenUsage");

test("parseAntigravityTokenLines sums input, cache_read, and output tokens per model step", () => {
  const now = Date.parse("2026-12-03T15:30:00Z");
  const usage = parseAntigravityTokenLines([
    JSON.stringify({
      step_index: 1,
      source: "MODEL",
      type: "PLANNER_RESPONSE",
      created_at: "2026-12-03T14:10:00Z",
      input_tokens: 1000,
      cache_read_tokens: 500,
      output_tokens: 200
    }),
    JSON.stringify({
      step_index: 3,
      source: "MODEL",
      type: "PLANNER_RESPONSE",
      created_at: "2026-12-03T14:40:00Z",
      input_tokens: 300,
      cache_read_tokens: 0,
      output_tokens: 100
    }),
    JSON.stringify({
      step_index: 2,
      source: "USER",
      created_at: "2026-12-03T14:09:00Z",
      content: "hello"
    })
  ], { now });

  assert.equal(usage.isAvailable, true);
  assert.equal(usage.totalTokens, 2100);
  assert.ok(usage.hourly.length >= 2);
  assert.equal(usage.daily.length, 1);
  assert.equal(usage.daily[0].tokens, 2100);
});

test("parseAntigravityTokenLines respects cutoffMs and skips malformed lines", () => {
  const now = Date.parse("2026-12-03T15:30:00Z");
  const cutoffMs = Date.parse("2026-12-02T00:00:00Z");
  const usage = parseAntigravityTokenLines([
    "not json",
    JSON.stringify({
      created_at: "2026-12-01T10:00:00Z",
      input_tokens: 5000,
      output_tokens: 100
    }),
    JSON.stringify({
      created_at: "2026-12-03T12:00:00Z",
      input_tokens: 400,
      cache_read_tokens: 100,
      output_tokens: 50
    })
  ], { cutoffMs, now });

  assert.equal(usage.isAvailable, true);
  assert.equal(usage.totalTokens, 550);
});

test("parseAntigravityTokenLines returns unavailable when no entries match", () => {
  const usage = parseAntigravityTokenLines([], { now: Date.parse("2026-12-03T15:30:00Z") });
  assert.equal(usage.isAvailable, false);
  assert.equal(usage.totalTokens, 0);
});
