(function exposeNotificationDigest(global) {
  function escapeHtml(value) {
    return String(value ?? "")
      .replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;")
      .replaceAll(">", "&gt;")
      .replaceAll('"', "&quot;")
      .replaceAll("'", "&#039;");
  }

  function notificationAlertColor(item = {}) {
    const color = String(item.meta?.alertColor || "").toLowerCase();
    if (["red", "yellow", "blue", "green"].includes(color)) return color;
    return null;
  }

  function notificationColorClass(item = {}) {
    const color = notificationAlertColor(item);
    return ["red", "yellow", "blue", "green"].includes(color) ? ` alert-color-${color}` : "";
  }

  function notificationTierLabel(item = {}) {
    const color = notificationAlertColor(item);
    return {
      red: "危急",
      yellow: "预警",
      blue: "提示",
      green: "普通"
    }[color] || {
      critical: "危急",
      danger: "危急",
      warning: "预警",
      info: "普通",
      success: "普通"
    }[item.level] || "普通";
  }

  function normalizeDigest(digest = {}) {
    const severity = ["danger", "warning", "info"].includes(digest.severity) ? digest.severity : "info";
    const alertColor = ["red", "yellow", "blue", "green"].includes(digest.alertColor)
      ? digest.alertColor
      : null;
    const title = String(digest.title || digest.headline || "暂无新通知");
    return {
      title,
      headline: title,
      summary: String(digest.summary || "当前没有需要关注的新通知。"),
      priority: String(digest.priority || "none"),
      severity,
      alertColor,
      category: String(digest.category || "system"),
      iconKey: String(digest.iconKey || "bell"),
      source: String(digest.primarySource || digest.source || "system"),
      unreadCount: Math.max(0, Number(digest.unreadCount) || 0),
      generatedAt: Number.isFinite(Number(digest.generatedAt)) ? Number(digest.generatedAt) : null,
      groups: Array.isArray(digest.groups) ? digest.groups : [],
      sourceIds: Array.isArray(digest.sourceIds) ? digest.sourceIds : []
    };
  }

  const LEVEL_RANK = { critical: 4, danger: 4, warning: 3, success: 2, info: 1 };

  function selectDigestItems(digest = {}, items = []) {
    const value = normalizeDigest(digest);
    const ids = new Set(value.sourceIds.map(String));
    const represented = ids.size
      ? items.filter((item) => ids.has(String(item.sourceId || item.id)))
      : items.filter((item) => item.unread);
    return represented.slice().sort((left, right) =>
      (LEVEL_RANK[right.level] || 0) - (LEVEL_RANK[left.level] || 0)
        || Number(right.createdAt || 0) - Number(left.createdAt || 0)
    );
  }

  function renderDigestDrawerList(digest, items, { sourceLabel, relativeTime, severityClass } = {}) {
    const list = selectDigestItems(digest, items);
    if (!list.length) return '<div class="notification-drawer-empty"><strong>暂无需要处理的通知</strong></div>';
    return `<div class="notification-drawer-list">${list.map((item) => `
      <button class="notification-drawer-item level-${escapeHtml(severityClass?.(item) || item.level || "info")}${notificationColorClass(item)}" type="button" data-notification-drawer-item="${escapeHtml(item.id)}">
        <span><i class="notification-status-dot" aria-hidden="true"></i>${escapeHtml(sourceLabel?.(item.source) || item.source || "WinPlate")}</span>
        <strong>${escapeHtml(item.title || "通知")}</strong>
        <p>${escapeHtml(item.body || item.message || "暂无详细内容。")}</p>
        <small>${escapeHtml(relativeTime?.(item.createdAt) || "")}${item.unread ? " · 未读" : " · 已读"}</small>
      </button>`).join("")}</div>`;
  }

  function renderGroups(digest) {
    const groups = normalizeDigest(digest).groups;
    if (!groups.length) return '<p class="notification-digest-groups-empty">没有待归类的通知</p>';
    return `<div class="notification-digest-groups">${groups.map((group) => `
      <article class="notification-digest-group severity-${escapeHtml(group.severity || "info")}">
        <header><strong>${escapeHtml(group.label)}</strong><span>${Math.max(0, Number(group.count) || 0)}</span></header>
        <p>${escapeHtml(group.summary)}</p>
      </article>`).join("")}</div>`;
  }

  function digestSummaryItems(summary) {
    const text = String(summary || "").trim();
    if (!text) return [];
    const markdownLines = text.split(/\r?\n/).flatMap((line) => {
      const trimmed = line.trim();
      if (!trimmed) return [];
      const markdownItem = trimmed.match(/^(?:[-*+] |\d+[.)] )(.*)$/);
      if (markdownItem) return [markdownItem[1]];
      return trimmed.split(/\s*(?:；|;)\s*|\s+-\s+/);
    });
    return markdownLines.map((line) => line
      .replace(/^#{1,6}\s+/, "")
      .trim()
    ).filter(Boolean);
  }

  function renderDigestSummary(summary, { compact = false } = {}) {
    const items = digestSummaryItems(summary);
    const visibleItems = compact ? items.slice(0, 4) : items;
    if (!visibleItems.length) {
      return '<p class="notification-digest-summary-empty">当前没有需要关注的新通知。</p>';
    }
    const remaining = items.length - visibleItems.length;
    return `<div class="notification-digest-summary markdown-content" aria-label="摘要内容">
      <ul>${visibleItems.map((item) => `<li>${escapeHtml(item)}</li>`).join("")}</ul>
      ${remaining > 0 ? `<span class="notification-digest-summary-more">另有 ${remaining} 条更新</span>` : ""}
    </div>`;
  }

  function renderDigestCard(digest, { compact = false } = {}) {
    const value = normalizeDigest(digest);
    const iconKey = "sparkles";
    const alertColorClass = value.alertColor ? ` alert-color-${value.alertColor}` : "";
    return `
      <section class="notification-digest-card severity-${escapeHtml(value.severity)}${alertColorClass} ${compact ? "compact" : ""}" aria-label="通知摘要" ${compact ? "" : 'role="button" tabindex="0" aria-expanded="false" aria-controls="notification-digest-drawer" data-notification-digest-open="true"'}>
        <div class="notification-digest-heading">
          <span class="notification-digest-kicker">${global.WinPlateSmartNotificationIcons.renderSmartNotificationIcon(iconKey)}通知摘要</span>
          <span class="notification-digest-count">${value.unreadCount} 未读</span>
        </div>
        <h2>${escapeHtml(value.headline)}</h2>
        ${renderDigestSummary(value.summary, { compact })}
        ${compact ? "" : renderGroups(value)}
      </section>`;
  }

  /**
   * Capsule hover preview — product-style single surface.
   * Neutral glass card; severity only via pill + micro accent (no loud fills).
   */
  function renderCapsuleTooltip(digest) {
    const value = normalizeDigest(digest);
    const severityLabel = notificationTierLabel({
      level: value.severity,
      meta: { alertColor: value.alertColor }
    });
    const items = digestSummaryItems(value.summary).slice(0, 3);
    const body = items.length
      ? `<ul class="notification-capsule-list">${items.map((item) => `<li>${escapeHtml(item)}</li>`).join("")}</ul>`
      : `<p class="notification-capsule-empty">${escapeHtml(value.summary || "当前没有需要关注的新通知。")}</p>`;
    const unreadLabel = value.unreadCount > 99 ? "99+" : String(value.unreadCount);
    const sourceLabel = {
      codex: "Codex",
      chatgpt: "ChatGPT",
      mail: "QQ 邮箱",
      qweather: "QWeather"
    }[value.source] || "WinPlate";
    const groupCount = value.groups.reduce((total, group) => total + Math.max(0, Number(group?.count) || 0), 0);
    const contextLabel = value.unreadCount
      ? `${sourceLabel} · ${unreadLabel} 条未读`
      : groupCount
        ? `${sourceLabel} · ${groupCount} 条更新`
        : `${sourceLabel} · 刚刚同步`;
    const alertColorClass = value.alertColor ? ` alert-color-${value.alertColor}` : "";
    return `
      <article class="notification-capsule-card severity-${escapeHtml(value.severity)}${alertColorClass}" role="tooltip" aria-label="通知预览">
        <header class="notification-capsule-header">
          <div class="notification-capsule-meta">
            <span class="notification-capsule-pill" aria-hidden="true">
              ${global.WinPlateSmartNotificationIcons.renderSmartNotificationIcon("sparkles")}
              <span>摘要</span>
            </span>
            <span class="notification-capsule-level">${severityLabel}</span>
          </div>
          ${value.unreadCount
            ? `<span class="notification-capsule-badge" aria-label="${value.unreadCount} 条未读">${unreadLabel}</span>`
            : `<span class="notification-capsule-badge is-clear">0</span>`}
        </header>
        <h2 class="notification-capsule-title">${escapeHtml(value.headline)}</h2>
        <div class="notification-capsule-body">${body}</div>
        <footer class="notification-capsule-footer">
          <span class="notification-capsule-context">${escapeHtml(contextLabel)}</span>
          <span class="notification-capsule-footer-action">打开通知中心 <b aria-hidden="true">→</b></span>
        </footer>
      </article>`;
  }

  function renderRawNotifications(items, { expanded = false, sourceLabel, levelLabel, relativeTime, severityClass } = {}) {
    const list = Array.isArray(items) ? items : [];
    // Baseline markup remains <details class="notification-raw-section"> when collapsed.
    const rows = list.length ? `<div class="notification-page-list">${list.map((item) => `
      <article class="notification-page-item source-${escapeHtml(item.source)} level-${escapeHtml(severityClass?.(item) || item.level || "info")}${notificationColorClass(item)} ${item.unread ? "unread" : ""}" data-notification-open="${escapeHtml(item.id)}">
        <div class="notification-page-main">
          <span class="notification-source">${escapeHtml(sourceLabel?.(item.source) || item.source || "WinPlate")}</span>
          <h2>${escapeHtml(item.title)}</h2>
          ${item.body || item.message ? `<p>${escapeHtml(item.body || item.message)}</p>` : ""}
          <footer>
            <span>${escapeHtml(levelLabel?.(item.level, item) || item.level || "信息")}</span>
            <time>${escapeHtml(relativeTime?.(item.createdAt) || "")}</time>
          </footer>
        </div>
        <button class="notification-read-button" type="button" data-notification-read="${escapeHtml(item.id)}" ${item.unread ? "" : "disabled"}>
          ${item.unread ? "标记已读" : "已读"}
        </button>
      </article>`).join("")}</div>` : `
        <div class="notification-empty-state"><strong>暂无原始通知</strong><span>新的来源事件会在这里保留。</span></div>`;
    return `
      <details class="notification-raw-section"${expanded ? " open" : ""}>
        <summary><span>原始通知</span><small>${list.length} 条</small></summary>
        ${rows}
      </details>`;
  }

  function notificationMatchesId(item, notificationId) {
    const id = String(notificationId || "").trim();
    if (!id || !item) return false;
    return String(item.id) === id
      || (Array.isArray(item.memberIds) && item.memberIds.some((memberId) => String(memberId) === id));
  }

  function filterNotificationItems(items = [], filters = {}) {
    const source = String(filters.source || "all");
    const state = String(filters.state || "all");
    const pinnedId = filters.pinnedId;
    return (Array.isArray(items) ? items : []).filter((item) => {
      if (source !== "all" && String(item.source) !== source) return false;
      if (notificationMatchesId(item, pinnedId)) return true;
      if (state === "unread" && filters.openedInUnreadView?.has(String(item.id))) return true;
      return state === "all" || (state === "unread" ? Boolean(item.unread) : !item.unread);
    });
  }

  function notificationSourceCounts(items = []) {
    const sourceOrder = ["codex", "chatgpt", "mail", "qweather"];
    return [...(Array.isArray(items) ? items : []).reduce((counts, item) => {
      const source = String(item?.source || "system");
      if (sourceOrder.includes(source)) counts.set(source, (counts.get(source) || 0) + 1);
      return counts;
    }, new Map(sourceOrder.map((source) => [source, 0]))).entries()]
      .map(([source, count]) => ({ source, count }));
  }

  function dateGroupLabel(date, now) {
    const local = new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
    const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const days = Math.round((today - local) / 86_400_000);
    const suffix = `${date.getMonth() + 1}月${date.getDate()}日`;
    return days === 0 ? `今天 ${suffix}` : days === 1 ? `昨天 ${suffix}` : suffix;
  }

  function groupNotificationItemsByDate(items = [], now = new Date()) {
    const groups = new Map();
    for (const item of [...(Array.isArray(items) ? items : [])].sort((a, b) => Number(b.createdAt || 0) - Number(a.createdAt || 0))) {
      const date = new Date(Number(item.createdAt || 0));
      const key = `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
      if (!groups.has(key)) groups.set(key, { key, label: dateGroupLabel(date, now), items: [] });
      groups.get(key).items.push(item);
    }
    return [...groups.values()];
  }

  function renderNotificationTimeline(items, {
    selectedId = null, sourceLabel, sourceIcon, levelLabel, absoluteTime, relativeTime,
    severityClass, inlineDetail = () => "", now = new Date()
  } = {}) {
    const groups = groupNotificationItemsByDate(items, now);
    if (!groups.length) {
      return '<div class="notification-timeline-empty"><strong>没有匹配的通知</strong><span>尝试调整筛选条件。</span></div>';
    }
    return `<div class="notification-timeline">${groups.map((group) => `
      <section class="notification-date-group" aria-label="${escapeHtml(group.label)}">
        <h2 class="notification-date-label">${escapeHtml(group.label)}<small>${group.items.length} 条</small></h2>
        ${group.items.map((item) => {
          const selected = String(item.id) === String(selectedId);
          const emphasis = severityClass?.(item) || item.level || "info";
          const showLevel = emphasis !== "info" || notificationColorClass(item);
          return `<article class="notification-timeline-entry level-${escapeHtml(emphasis)}${notificationColorClass(item)} ${item.unread ? "unread" : "read"} ${selected ? "selected" : ""}${Number(item.updateCount) > 1 ? " stacked" : ""}">
            <button class="notification-timeline-row" type="button" data-notification-select="${escapeHtml(item.id)}" aria-expanded="${selected}">
              <span class="notification-source-icon source-${escapeHtml(item.source || "system")}">
                ${sourceIcon?.(item.source) || ""}
                ${item.unread ? '<span class="unread-badge" role="img" aria-label="未读"></span>' : ""}
              </span>
              <span class="notification-timeline-main">
                <span class="notification-timeline-title"><strong>${escapeHtml(item.title || "通知")}</strong>${Number(item.updateCount) > 1 ? `<em class="notification-update-count">${Math.max(2, Number(item.updateCount))} 条更新</em>` : ""}</span>
                <time title="${escapeHtml(relativeTime?.(item.createdAt) || "")}">${escapeHtml(absoluteTime?.(item.createdAt) || relativeTime?.(item.createdAt) || "")}</time>
                <span class="notification-excerpt"><strong>${escapeHtml(sourceLabel?.(item.source) || item.source || "WinPlate")}</strong>${escapeHtml(item.body || item.message || "暂无详细内容。")}</span>
                ${showLevel ? `<span class="notification-timeline-meta"><span>${escapeHtml(levelLabel?.(item.level, item) || item.level || "信息")}</span></span>` : ""}
              </span>
            </button>
            ${item.unread && !isAcknowledgementRequired(item) ? `<button class="notification-quick-read" type="button" data-notification-read="${escapeHtml(item.id)}" title="标记已读" aria-label="标记已读：${escapeHtml(item.title || "通知")}">✓</button>` : ""}
            ${selected ? `<div class="notification-expansion"><div>${inlineDetail(item)}</div></div>` : ""}
          </article>`;
        }).join("")}
      </section>`).join("")}</div>`;
  }

  function isAcknowledgementRequired(item = {}) {
    const meta = item.meta && typeof item.meta === "object" ? item.meta : {};
    return item.source === "qweather"
      && item.unread === true
      && meta.alertColor === "red"
      && !["resolved", "cancelled", "ended"].includes(meta.lifecycle);
  }

  function renderNotificationList(items, { selectedId = null, sourceLabel, levelLabel, relativeTime, severityClass } = {}) {
    const list = Array.isArray(items) ? items : [];
    if (!list.length) {
      return '<div class="notification-master-empty"><strong>没有匹配的通知</strong><span>尝试调整筛选条件。</span></div>';
    }
    return `<div class="notification-master-list">${list.map((item) => {
      const selected = String(item.id) === String(selectedId);
      const emphasis = severityClass?.(item) || item.level || "info";
      return `
        <button class="notification-master-row source-${escapeHtml(item.source)} level-${escapeHtml(emphasis)}${notificationColorClass(item)} ${item.unread ? "unread" : ""} ${selected ? "selected" : ""}"
          type="button" aria-pressed="${selected}" data-notification-select="${escapeHtml(item.id)}">
          <span class="notification-source">${escapeHtml(sourceLabel?.(item.source) || item.source || "WinPlate")}</span>
          <strong>${escapeHtml(item.title || "通知")}</strong>
          <p>${escapeHtml(item.body || item.message || "暂无详细内容。")}</p>
          <small>${escapeHtml(levelLabel?.(item.level, item) || item.level || "信息")} · ${escapeHtml(relativeTime?.(item.createdAt) || "")}${item.unread ? " · 未读" : ""}</small>
        </button>`;
    }).join("")}</div>`;
  }

  global.WinPlateNotificationDigest = {
    normalizeDigest,
    selectDigestItems,
    renderDigestDrawerList,
    renderDigestCard,
    renderCapsuleTooltip,
    digestSummaryItems,
    renderDigestSummary,
    renderGroups,
    renderRawNotifications,
    notificationMatchesId,
    filterNotificationItems,
    notificationSourceCounts,
    groupNotificationItemsByDate,
    notificationAlertColor,
    notificationTierLabel,
    renderNotificationTimeline,
    renderNotificationList,
    isAcknowledgementRequired
  };
})(window);
