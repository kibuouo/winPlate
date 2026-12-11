const test = require("node:test");
const assert = require("node:assert/strict");
const { EventEmitter } = require("node:events");
const {
  clearAntigravityUsageCache,
  parseAntigravityUsageResponse,
  parseAntigravityUsageText,
  readAntigravityUsage,
  resolveAntigravityLaunch
} = require("./antigravityUsage");

const SAMPLE_USAGE_JSON = {
  conversation_id: "",
  status: "SUCCESS",
  response: "Gemini Models\tWeekly Limit Remaining\t94%\t2026-12-08T14:48:13Z\nGemini Models\tFive Hour Limit Remaining\t96%\t2026-12-03T16:04:19Z\nClaude and GPT models\tWeekly Limit Remaining\t0%\t2026-12-04T08:49:16Z\nClaude and GPT models\tFive Hour Limit Remaining\tdisabled\t\n",
  duration_seconds: 0,
  num_turns: 0,
  usage: { input_tokens: 0, output_tokens: 0, thinking_tokens: 0, cache_read_tokens: 0, total_tokens: 0 },
  command: {
    name: "usage",
    data: {
      groups: [
        {
          name: "Gemini Models",
          buckets: [
            {
              id: "gemini-weekly",
              name: "Weekly Limit Remaining",
              window: "weekly",
              remaining_fraction: 0.9438436,
              reset_time: "2026-12-08T14:48:13Z"
            },
            {
              id: "gemini-5h",
              name: "Five Hour Limit Remaining",
              window: "5h",
              remaining_fraction: 0.9571618,
              reset_time: "2026-12-03T16:04:19Z"
            }
          ]
        },
        {
          name: "Claude and GPT models",
          buckets: [
            {
              id: "3p-weekly",
              name: "Weekly Limit Remaining",
              window: "weekly",
              remaining_fraction: 0,
              reset_time: "2026-12-04T08:49:16Z"
            },
            {
              id: "3p-5h",
              name: "Five Hour Limit Remaining",
              window: "5h",
              disabled: true,
              remaining_fraction: 1
            }
          ]
        }
      ]
    }
  }
};

function makeFakeSpawn({ stdout = "", stderr = "", code = 0, error = null } = {}) {
  return () => {
    const proc = new EventEmitter();
    proc.stdout = new EventEmitter();
    proc.stderr = new EventEmitter();
    proc.kill = () => {};
    process.nextTick(() => {
      if (error) {
        proc.emit("error", error);
        return;
      }
      if (stdout) proc.stdout.emit("data", Buffer.from(stdout, "utf8"));
      if (stderr) proc.stderr.emit("data", Buffer.from(stderr, "utf8"));
      proc.emit("exit", code);
    });
    return proc;
  };
}

test("parseAntigravityUsageResponse maps Gemini weekly/5h and ignores disabled 3p 5h bucket", () => {
  const now = Date.parse("2026-12-03T11:30:00Z");
  const usage = parseAntigravityUsageResponse(SAMPLE_USAGE_JSON, { now });

  assert.equal(usage.status, "Normal");
  assert.equal(usage.source, "antigravity-cli");
  assert.equal(usage.remainingPct, 94);
  assert.equal(usage.usedPct, 6);
  assert.equal(usage.resetText, "5d 3h");
  assert.equal(usage.windows.sevenDay.remainingPct, 94);
  assert.equal(usage.windows.fiveHour.remainingPct, 96);
  assert.equal(usage.windows.fiveHour.resetText, "4h 35m");
  assert.equal(usage.thirdPartyQuota.name, "Claude and GPT models");
  assert.equal(usage.thirdPartyQuota.weekly.remainingPct, 0);
  assert.equal(usage.thirdPartyQuota.fiveHour, null);
});

test("parseAntigravityUsageText parses tab-separated fallback output", () => {
  const now = Date.parse("2026-12-03T11:30:00Z");
  const usage = parseAntigravityUsageText(SAMPLE_USAGE_JSON.response, { now });

  assert.equal(usage.status, "Normal");
  assert.equal(usage.remainingPct, 94);
  assert.equal(usage.windows.fiveHour.remainingPct, 96);
  assert.equal(usage.thirdPartyQuota.weekly.remainingPct, 0);
  assert.equal(usage.thirdPartyQuota.fiveHour, null);
});

test("resolveAntigravityLaunch finds default Windows agy install location", () => {
  const expected = "C:\\Users\\demo\\AppData\\Local\\agy\\bin\\agy.exe";
  const launch = resolveAntigravityLaunch({
    platform: "win32",
    homeDir: "C:\\Users\\demo",
    localAppData: "C:\\Users\\demo\\AppData\\Local",
    environment: { PATH: "" },
    fileSystem: {
      statSync: (candidate) => {
        if (candidate === expected) return { isFile: () => true };
        throw new Error("ENOENT");
      }
    }
  });
  assert.equal(launch.command, expected);
  assert.equal(launch.shell, false);
});

test("readAntigravityUsage caches successful reads and degrades to Cached on failure", async () => {
  clearAntigravityUsageCache();
  try {
    const live = await readAntigravityUsage({
      force: true,
      now: Date.parse("2026-12-03T11:30:00Z"),
      launch: { command: "agy.exe", args: [], shell: false },
      spawnImpl: makeFakeSpawn({ stdout: JSON.stringify(SAMPLE_USAGE_JSON), code: 0 })
    });
    assert.equal(live.status, "Normal");
    assert.equal(live.remainingPct, 94);

    const degraded = await readAntigravityUsage({
      force: true,
      now: Date.parse("2026-12-03T11:35:00Z"),
      launch: { command: "agy.exe", args: [], shell: false },
      spawnImpl: makeFakeSpawn({ stderr: "network error", code: 1 })
    });
    assert.equal(degraded.status, "Cached");
    assert.equal(degraded.source, "antigravity-cli-cache");
    assert.equal(degraded.remainingPct, 94);
  } finally {
    clearAntigravityUsageCache();
  }
});

test("readAntigravityUsage returns Unconfigured when agy exits with code 2 (API key / not signed in)", async () => {
  clearAntigravityUsageCache();
  try {
    const usage = await readAntigravityUsage({
      force: true,
      launch: { command: "agy.exe", args: [], shell: false },
      spawnImpl: makeFakeSpawn({ stderr: "No account quota for GEMINI_API_KEY", code: 2 })
    });
    assert.equal(usage.status, "Unconfigured");
    assert.equal(usage.remainingPct, null);
  } finally {
    clearAntigravityUsageCache();
  }
});
