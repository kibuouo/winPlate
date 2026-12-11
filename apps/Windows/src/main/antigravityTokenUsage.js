const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const {
  aggregateTokenUsage,
  unavailableTokenUsage
} = require("./agentTokenUsageAggregator");

const HISTORY_HORIZON_DAYS = 30;
const READ_TIMEOUT_MS = 4_000;
const MAX_FILES = 48;
const CACHE_TTL_MS = 60_000;

let cachedUsage = null;
let cachedAt = 0;
let pendingRead = null;

function resolveAntigravityHome() {
  const fromEnv = String(process.env.ANTIGRAVITY_HOME || "").trim();
  if (fromEnv) return fromEnv;
  return path.join(os.homedir(), ".gemini", "antigravity");
}

function toNonNegativeInt(value) {
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
    return Math.trunc(value);
  }
  if (typeof value === "string" && /^\d+$/.test(value.trim())) {
    return Number(value.trim());
  }
  return 0;
}

function parseTimestampMs(value) {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value < 1e12 ? value * 1000 : value;
  }
  if (typeof value === "string" && value.trim()) {
    const parsed = Date.parse(value.trim());
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

/**
 * Parse Antigravity transcript JSONL lines.
 * Each model step records `created_at`, `input_tokens`, `cache_read_tokens`, `output_tokens`.
 */
function parseAntigravityTokenLines(lines, { cutoffMs = 0, now = Date.now() } = {}) {
  const entries = [];
  for (const line of Array.isArray(lines) ? lines : []) {
    if (!line || (!line.includes("input_tokens") && !line.includes("output_tokens") && !line.includes("total_tokens"))) {
      continue;
    }
    let root;
    try {
      root = JSON.parse(line);
    } catch {
      continue;
    }
    const dateMs = parseTimestampMs(root?.created_at ?? root?.timestamp);
    if (dateMs == null || dateMs < cutoffMs) continue;

    const total = root?.total_tokens != null
      ? toNonNegativeInt(root.total_tokens)
      : toNonNegativeInt(root?.input_tokens)
        + toNonNegativeInt(root?.cache_read_tokens)
        + toNonNegativeInt(root?.output_tokens);
    if (total <= 0) continue;

    entries.push({ date: dateMs, tokens: total });
  }
  return aggregateTokenUsage(entries, now);
}

function collectTranscriptFiles(root, modifiedAfterMs) {
  const brainDir = path.join(root, "brain");
  if (!brainDir || !fs.existsSync(brainDir)) return [];

  let directories = [];
  try {
    directories = fs.readdirSync(brainDir, { withFileTypes: true });
  } catch {
    return [];
  }

  const results = [];
  for (const entry of directories) {
    if (!entry.isDirectory()) continue;
    const candidate = path.join(brainDir, entry.name, ".system_generated", "logs", "transcript.jsonl");
    let stat;
    try {
      stat = fs.statSync(candidate);
    } catch {
      continue;
    }
    if (!stat.isFile()) continue;
    if (stat.mtimeMs >= modifiedAfterMs) {
      results.push({ path: candidate, modified: stat.mtimeMs });
    }
  }
  return results.sort((a, b) => b.modified - a.modified).map((item) => item.path);
}

function readLinesFromFile(filePath, deadline) {
  const lines = [];
  let handle;
  try {
    handle = fs.openSync(filePath, "r");
  } catch {
    return { lines, readable: false };
  }
  try {
    const buffer = Buffer.alloc(64 * 1024);
    let pending = "";
    while (Date.now() < deadline) {
      const bytes = fs.readSync(handle, buffer, 0, buffer.length, null);
      if (bytes <= 0) break;
      pending += buffer.subarray(0, bytes).toString("utf8");
      const parts = pending.split("\n");
      pending = parts.pop() || "";
      for (const part of parts) {
        const line = part.trim();
        if (line) lines.push(line);
      }
    }
    if (pending.trim()) lines.push(pending.trim());
    return { lines, readable: true };
  } finally {
    try { fs.closeSync(handle); } catch {}
  }
}

function readAntigravityTokenUsageFromDisk(now = Date.now()) {
  const earliestDay = new Date(now);
  earliestDay.setHours(0, 0, 0, 0);
  earliestDay.setDate(earliestDay.getDate() - HISTORY_HORIZON_DAYS);
  const cutoffMs = earliestDay.getTime();
  const files = collectTranscriptFiles(resolveAntigravityHome(), cutoffMs);
  if (!files.length) return unavailableTokenUsage(now);

  const deadline = Date.now() + READ_TIMEOUT_MS;
  const lines = [];
  let anyReadable = false;
  for (const file of files.slice(0, MAX_FILES)) {
    if (Date.now() >= deadline) break;
    const result = readLinesFromFile(file, deadline);
    if (result.readable) {
      anyReadable = true;
      lines.push(...result.lines);
    }
  }
  if (!anyReadable) return unavailableTokenUsage(now);
  return parseAntigravityTokenLines(lines, { cutoffMs, now });
}

async function readAntigravityTokenUsage({ force = false, now = Date.now() } = {}) {
  if (!force && cachedUsage && now - cachedAt < CACHE_TTL_MS) {
    return cachedUsage;
  }
  if (pendingRead) return pendingRead;

  pendingRead = Promise.resolve()
    .then(() => readAntigravityTokenUsageFromDisk(now))
    .catch(() => unavailableTokenUsage(now))
    .then((usage) => {
      cachedAt = Date.now();
      cachedUsage = usage;
      return usage;
    })
    .finally(() => {
      pendingRead = null;
    });
  return pendingRead;
}

function clearAntigravityTokenUsageCache() {
  cachedUsage = null;
  cachedAt = 0;
  pendingRead = null;
}

module.exports = {
  parseAntigravityTokenLines,
  readAntigravityTokenUsage,
  clearAntigravityTokenUsageCache,
  resolveAntigravityHome
};
