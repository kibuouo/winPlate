const mockStatus = {
  github: {
    source: "loading",
    name: "GitHub",
    username: "@loading",
    profileUrl: "https://github.com",
    avatarUrl: "",
    repos: 0,
    followers: 0,
    project: "Loading...",
    commitsThisMonth: 0,
    streakDays: 0,
    status: "Loading",
    language: "Unknown",
    stars: 0,
    updatedText: "",
    contributions30d: Array(30).fill(0),
    contributionMonths: []
  },
  codex: {
    source: "mock",
    remainingPct: 69,
    usedPct: 31,
    resetText: "15:23",
    updatedAt: Date.now(),
    windowHours: 5,
    status: "Normal",
    windows: {
      fiveHour: { remainingPct: 69, usedPct: 31, resetText: "1h 27m" },
      sevenDay: { remainingPct: 84, usedPct: 16, resetText: "6d 20h" }
    }
  },
  deepseek: {
    source: "deepseek-api",
    configured: false,
    available: false,
    balances: [],
    updatedAt: null,
    status: "Unconfigured"
  },
  antigravity: {
    source: "antigravity-cli",
    remainingPct: null,
    usedPct: null,
    resetText: undefined,
    resetClock: undefined,
    resetAt: null,
    windows: { fiveHour: null, sevenDay: null },
    groups: [],
    thirdPartyQuota: null,
    status: "Unavailable",
    updatedAt: null,
    raw: ""
  },
  heart: {
    heartRate: null,
    stepCount: null,
    activeEnergy: null,
    unit: "bpm",
    source: "等待 iPhone",
    updatedAt: null,
    syncState: "waiting"
  },
  weather: {
    source: "unconfigured",
    icon: "101",
    temperature: "--",
    condition: "请配置天气位置",
    location: "",
    precipitationProbability: 20,
    precipitation: 0,
    pressure: 1008,
    visibility: 16,
    weatherSummary: "请在设置中手动选择城市，或授权系统定位。",
    forecast: []
  }
};

if (typeof module !== "undefined") {
  module.exports = { mockStatus };
}
