const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawn } = require("node:child_process");

const READ_TIMEOUT_MS = 12_000;
const SUCCESS_CACHE_TTL_MS = 5 * 60_000;
const FAILURE_CACHE_TTL_MS = 60_000;

let cachedUsage = null;
let cachedAt = 0;
let lastSuccessfulUsage = null;
let pendingRead = null;

function clampPercent(value) {
  const number = Number(value);
  if (!Number.isFinite(number)) return null;
  return Math.max(0, Math.min(100, Math.round(number)));
}

function formatResetTimestamp(resetAtMs, now = Date.now()) {
  if (!Number.isFinite(resetAtMs)) return undefined;
  const remainingMinutes = Math.max(0, Math.ceil((resetAtMs - now) / 60_000));
  const days = Math.floor(remainingMinutes / 1440);
  const hours = Math.floor((remainingMinutes % 1440) / 60);
  const minutes = remainingMinutes % 60;
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  return `${minutes}m`;
}

function formatResetClock(resetAtMs) {
  if (!Number.isFinite(resetAtMs)) return undefined;
  return new Intl.DateTimeFormat("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false
  }).format(new Date(resetAtMs));
}

function envValue(environment, name) {
  const key = Object.keys(environment || {}).find(
    (candidate) => candidate.toLowerCase() === name.toLowerCase()
  );
  return key ? environment[key] : undefined;
}

function existingExecutableOnPath(pathValue, names, fileSystem = fs, pathImpl = path) {
  const dirs = String(pathValue || "")
    .split(pathImpl.delimiter)
    .map((directory) => directory.trim())
    .filter(Boolean);
  for (const directory of dirs) {
    for (const name of names) {
      const candidate = pathImpl.join(directory, name);
      try {
        if (fileSystem.statSync(candidate).isFile()) return candidate;
      } catch {}
    }
  }
  return null;
}

function resolveAntigravityBinaryCandidates({
  platform = process.platform,
  homeDir = os.homedir(),
  localAppData = envValue(process.env, "LOCALAPPDATA"),
  environment = process.env
} = {}) {
  const pathImpl = platform === "win32" ? path.win32 : path.posix;
  const configured = String(envValue(environment, "AGY_CLI_PATH") || "").trim();
  const candidates = [];
  if (configured) candidates.push(configured);

  if (platform === "win32") {
    if (localAppData) {
      candidates.push(pathImpl.join(localAppData, "agy", "bin", "agy.exe"));
    }
    if (homeDir) {
      candidates.push(
        pathImpl.join(homeDir, "AppData", "Local", "agy", "bin", "agy.exe"),
        pathImpl.join(homeDir, ".local", "bin", "agy.exe")
      );
    }
  } else {
    if (homeDir) {
      candidates.push(pathImpl.join(homeDir, ".local", "bin", "agy"));
    }
    candidates.push("/opt/homebrew/bin/agy", "/usr/local/bin/agy");
  }
  return [...new Set(candidates.filter(Boolean))];
}

function resolveAntigravityLaunch({
  platform = process.platform,
  homeDir = os.homedir(),
  localAppData = envValue(process.env, "LOCALAPPDATA"),
  environment = process.env,
  fileSystem = fs
} = {}) {
  const pathImpl = platform === "win32" ? path.win32 : path.posix;
  const configured = String(envValue(environment, "AGY_CLI_PATH") || "").trim();
  if (configured) {
    try {
      if (fileSystem.statSync(configured).isFile()) {
        return { command: configured, args: [], shell: false };
      }
    } catch {}
  }

  const pathNames = platform === "win32" ? ["agy.exe", "agy.cmd"] : ["agy"];
  const onPath = existingExecutableOnPath(envValue(environment, "PATH"), pathNames, fileSystem, pathImpl);
  if (onPath) {
    return { command: onPath, args: [], shell: false };
  }

  for (const candidate of resolveAntigravityBinaryCandidates({
    platform,
    homeDir,
    localAppData,
    environment
  })) {
    try {
      if (fileSystem.statSync(candidate).isFile()) {
        return { command: candidate, args: [], shell: false };
      }
    } catch {}
  }

  return {
    command: platform === "win32" ? "agy.exe" : "agy",
    args: [],
    shell: false
  };
}

function unavailableUsage(message, extra = {}) {
  return {
    source: "antigravity-cli",
    remainingPct: null,
    usedPct: null,
    resetText: undefined,
    resetClock: undefined,
    resetAt: null,
    windows: { fiveHour: null, sevenDay: null },
    groups: [],
    updatedAt: Date.now(),
    status: "Unavailable",
    raw: message,
    ...extra
  };
}

function parseIsoMs(value) {
  if (value == null || value === "") return null;
  const parsed = Date.parse(String(value));
  return Number.isFinite(parsed) ? parsed : null;
}

function normalizeBucket(raw, now = Date.now()) {
  if (!raw || typeof raw !== "object") return null;
  const disabled = Boolean(raw.disabled);
  const windowKind = String(raw.window || "").trim().toLowerCase();
  const id = String(raw.id || "").trim();
  const name = String(raw.name || "").trim();
  const resetAt = parseIsoMs(raw.reset_time ?? raw.resetTime);

  if (disabled) {
    return {
      id,
      name,
      window: windowKind,
      disabled: true,
      remainingPct: null,
      usedPct: null,
      resetAt,
      resetText: formatResetTimestamp(resetAt, now),
      resetClock: formatResetClock(resetAt)
    };
  }

  let pct = null;
  if (typeof raw.remaining_fraction === "number" && Number.isFinite(raw.remaining_fraction)) {
    pct = clampPercent(raw.remaining_fraction * 100);
  } else if (typeof raw.remainingPct === "number" && Number.isFinite(raw.remainingPct)) {
    pct = clampPercent(raw.remainingPct);
  }
  if (pct === null) return null;

  return {
    id,
    name,
    window: windowKind,
    disabled: false,
    remainingPct: pct,
    usedPct: 100 - pct,
    resetAt,
    resetText: formatResetTimestamp(resetAt, now),
    resetClock: formatResetClock(resetAt)
  };
}

function classifyGroupBuckets(buckets = []) {
  let weekly = null;
  let fiveHour = null;
  for (const bucket of buckets) {
    if (!bucket) continue;
    const isWeekly = bucket.window === "weekly"
      || /weekly/i.test(bucket.id)
      || /weekly/i.test(bucket.name);
    const isFiveHour = bucket.window === "5h"
      || /5h/i.test(bucket.id)
      || /five\s*hour|5\s*h/i.test(bucket.name);
    if (isWeekly && !weekly) {
      weekly = bucket;
    } else if (isFiveHour && !fiveHour) {
      fiveHour = bucket;
    }
  }
  return { weekly, fiveHour };
}

function toCompactWindow(bucket) {
  if (!bucket || bucket.disabled || bucket.remainingPct === null) return null;
  return {
    remainingPct: bucket.remainingPct,
    usedPct: bucket.usedPct,
    resetText: bucket.resetText,
    resetClock: bucket.resetClock,
    resetAt: bucket.resetAt
  };
}

function parseAntigravityUsageResponse(payload, { now = Date.now(), source = "antigravity-cli" } = {}) {
  let root = payload;
  if (typeof payload === "string") {
    const trimmed = payload.trim();
    if (!trimmed) return unavailableUsage("Empty output from agy -p /usage", { source, updatedAt: now });
    try {
      root = JSON.parse(trimmed);
    } catch {
      return parseAntigravityUsageText(trimmed, { now, source });
    }
  }

  if (!root || typeof root !== "object") {
    return unavailableUsage("Invalid JSON output from agy -p /usage", { source, updatedAt: now });
  }

  if (root.status && String(root.status).toUpperCase() !== "SUCCESS") {
    const errorMessage = String(root.error || root.response || `agy status: ${root.status}`).trim();
    const isUnconfigured = /auth|sign in|login|api key|gemini_api_key/i.test(errorMessage);
    return unavailableUsage(errorMessage, {
      source,
      status: isUnconfigured ? "Unconfigured" : "Unavailable",
      updatedAt: now
    });
  }

  const rawGroups = Array.isArray(root?.command?.data?.groups)
    ? root.command.data.groups
    : Array.isArray(root?.data?.groups)
      ? root.data.groups
      : Array.isArray(root?.groups)
        ? root.groups
        : null;

  if (!rawGroups) {
    if (typeof root.response === "string" && root.response.trim()) {
      return parseAntigravityUsageText(root.response, { now, source });
    }
    return unavailableUsage("Antigravity usage response missing quota groups", { source, updatedAt: now });
  }

  const groups = rawGroups.map((group) => {
    const normalizedBuckets = (Array.isArray(group?.buckets) ? group.buckets : [])
      .map((bucket) => normalizeBucket(bucket, now))
      .filter(Boolean);
    const { weekly, fiveHour } = classifyGroupBuckets(normalizedBuckets);
    return {
      name: String(group?.name || "").trim() || "Antigravity",
      weekly: toCompactWindow(weekly),
      fiveHour: toCompactWindow(fiveHour),
      weeklyDisabled: Boolean(weekly?.disabled),
      fiveHourDisabled: Boolean(fiveHour?.disabled)
    };
  });

  return finalizeGroups(groups, { now, source });
}

function parseAntigravityUsageText(text, { now = Date.now(), source = "antigravity-cli" } = {}) {
  const lines = String(text || "")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);

  const byGroup = new Map();
  for (const line of lines) {
    const parts = line.split("\t");
    if (parts.length < 3) continue;
    const [groupName, bucketName, rawValue, rawReset] = parts;
    const key = groupName.trim();
    if (!key) continue;
    const entry = byGroup.get(key) || { name: key, buckets: [] };
    const valueText = rawValue.trim();
    const disabled = /^disabled$/i.test(valueText);
    const pctMatch = valueText.match(/^(\d+(?:\.\d+)?)\s*%$/);
    const remainingPct = disabled ? null : (pctMatch ? clampPercent(pctMatch[1]) : null);
    const windowKind = /weekly/i.test(bucketName)
      ? "weekly"
      : /five\s*hour|5\s*h/i.test(bucketName)
        ? "5h"
        : "";
    entry.buckets.push(normalizeBucket({
      id: `${key.toLowerCase().replace(/\s+/g, "-")}-${windowKind || "quota"}`,
      name: bucketName.trim(),
      window: windowKind,
      disabled,
      remainingPct,
      reset_time: rawReset?.trim() || null
    }, now));
    byGroup.set(key, entry);
  }

  if (!byGroup.size) {
    return unavailableUsage("No quota entries found in agy /usage output", { source, updatedAt: now });
  }

  const groups = [...byGroup.values()].map((group) => {
    const { weekly, fiveHour } = classifyGroupBuckets(group.buckets.filter(Boolean));
    return {
      name: group.name,
      weekly: toCompactWindow(weekly),
      fiveHour: toCompactWindow(fiveHour),
      weeklyDisabled: Boolean(weekly?.disabled),
      fiveHourDisabled: Boolean(fiveHour?.disabled)
    };
  });

  return finalizeGroups(groups, { now, source });
}

function finalizeGroups(groups, { now = Date.now(), source = "antigravity-cli" } = {}) {
  const geminiGroup = groups.find((group) => /gemini/i.test(group.name))
    || groups.find((group) => group.weekly || group.fiveHour)
    || null;
  const thirdPartyGroup = groups.find((group) => group !== geminiGroup && (group.weekly || group.fiveHour))
    || groups.find((group) => group !== geminiGroup)
    || null;

  const sevenDay = geminiGroup?.weekly || null;
  const fiveHour = geminiGroup?.fiveHour || null;
  const display = sevenDay || fiveHour;

  if (!display || display.remainingPct === null) {
    return unavailableUsage("Antigravity quota data unavailable", {
      source,
      groups,
      updatedAt: now
    });
  }

  return {
    source,
    remainingPct: display.remainingPct,
    usedPct: display.usedPct,
    resetText: display.resetText,
    resetClock: display.resetClock,
    resetAt: display.resetAt,
    windows: {
      fiveHour,
      sevenDay
    },
    groups,
    thirdPartyQuota: thirdPartyGroup
      ? {
          name: thirdPartyGroup.name,
          weekly: thirdPartyGroup.weekly,
          fiveHour: thirdPartyGroup.fiveHour
        }
      : null,
    updatedAt: now,
    status: "Normal",
    raw: ""
  };
}

function spawnAntigravityUsage({
  now = Date.now(),
  launch = resolveAntigravityLaunch(),
  spawnImpl = spawn
} = {}) {
  return new Promise((resolve) => {
    let proc;
    try {
      proc = spawnImpl(launch.command, [...launch.args, "-p", "/usage", "--output-format", "json"], {
        cwd: os.homedir(),
        env: process.env,
        windowsHide: true,
        shell: launch.shell,
        stdio: ["ignore", "pipe", "pipe"]
      });
    } catch (error) {
      resolve(unavailableUsage(error.message || "Failed to launch agy CLI", {
        status: error.code === "ENOENT" ? "Unconfigured" : "Unavailable",
        updatedAt: now
      }));
      return;
    }

    let stdout = "";
    let stderr = "";
    let finished = false;

    const finish = (usage) => {
      if (finished) return;
      finished = true;
      clearTimeout(timeoutTimer);
      try { proc.kill(); } catch {}
      resolve(usage);
    };

    proc.stdout?.on("data", (chunk) => {
      stdout += chunk.toString("utf8");
    });
    proc.stderr?.on("data", (chunk) => {
      stderr += chunk.toString("utf8");
    });
    proc.on("error", (error) => {
      const isMissing = error?.code === "ENOENT";
      finish(unavailableUsage(
        isMissing ? "未找到 agy CLI，请先安装 Antigravity CLI" : (error?.message || "agy CLI failed"),
        { status: isMissing ? "Unconfigured" : "Unavailable", updatedAt: now }
      ));
    });
    proc.on("exit", (code) => {
      if (finished) return;
      if (code === 2) {
        const message = stderr.trim() || stdout.trim() || "Antigravity 未登录或正在使用 API Key（无账号配额）";
        finish(unavailableUsage(message, { status: "Unconfigured", updatedAt: now }));
        return;
      }
      if (code !== 0 && !stdout.trim()) {
        const message = stderr.trim() || `agy exited with code ${code}`;
        const isUnconfigured = /auth|sign in|login|api key/i.test(message);
        finish(unavailableUsage(message, {
          status: isUnconfigured ? "Unconfigured" : "Unavailable",
          updatedAt: now
        }));
        return;
      }
      finish(parseAntigravityUsageResponse(stdout, { now }));
    });

    const timeoutTimer = setTimeout(() => {
      finish(unavailableUsage(stderr.trim() || "Timed out reading Antigravity quota", { updatedAt: now }));
    }, READ_TIMEOUT_MS);
  });
}

async function readAntigravityUsage(options = {}) {
  const { force = false, now = Date.now(), spawnImpl = spawn, launch } = options;
  const cacheTtl = cachedUsage?.status === "Normal"
    ? SUCCESS_CACHE_TTL_MS
    : FAILURE_CACHE_TTL_MS;
  if (!force && cachedUsage && Date.now() - cachedAt < cacheTtl) {
    return cachedUsage;
  }
  if (pendingRead) return pendingRead;

  pendingRead = spawnAntigravityUsage({
    now,
    spawnImpl,
    launch: launch || resolveAntigravityLaunch()
  })
    .catch((error) => unavailableUsage(error.message || "Antigravity usage failed", { updatedAt: now }))
    .then((usage) => {
      cachedAt = Date.now();
      if (usage.status === "Normal") {
        lastSuccessfulUsage = usage;
        cachedUsage = usage;
        return usage;
      }
      if (usage.status === "Unconfigured") {
        cachedUsage = usage;
        return usage;
      }
      if (lastSuccessfulUsage) {
        cachedUsage = {
          ...lastSuccessfulUsage,
          source: "antigravity-cli-cache",
          status: "Cached",
          raw: usage.raw
        };
        return cachedUsage;
      }
      cachedUsage = usage;
      return usage;
    })
    .finally(() => {
      pendingRead = null;
    });
  return pendingRead;
}

function clearAntigravityUsageCache() {
  cachedUsage = null;
  cachedAt = 0;
  lastSuccessfulUsage = null;
  pendingRead = null;
}

module.exports = {
  clearAntigravityUsageCache,
  parseAntigravityUsageResponse,
  parseAntigravityUsageText,
  readAntigravityUsage,
  resolveAntigravityBinaryCandidates,
  resolveAntigravityLaunch
};
