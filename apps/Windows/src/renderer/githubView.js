(function initGithubView(scope, factory) {
  const api = factory();
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (scope) scope.WinPlateGithubView = api;
})(typeof window !== "undefined" ? window : globalThis, () => {
  // Read live application state through explicit accessors; do not cache snapshots.
  function createGithubView(context) {
    function formattedGithubMonthLabel(key, fallback = "") {
      const date = new Date(`${key}-01T00:00:00`);
      if (Number.isNaN(date.getTime())) return fallback || key;
      return new Intl.DateTimeFormat("zh-CN", { year: "numeric", month: "long" }).format(date);
    }

    function githubShortMonthLabel(date, fallback = "") {
      if (Number.isNaN(date.getTime())) return fallback;
      return new Intl.DateTimeFormat("zh-CN", { month: "short" }).format(date);
    }

    function githubContributionCountLabel(count) {
      return `${Math.max(0, Number(count) || 0)} 次贡献`;
    }

    function githubYearHeatmap(months = []) {
      const items = months.map((month) => {
        const cells = (Array.isArray(month.levels) ? month.levels : []).map((value) => {
          const level = Math.max(0, Math.min(4, Number(value) || 0));
          return `<i class="github-year-cell level-${level}"></i>`;
        }).join("");
        const date = new Date(`${month.key}-01T00:00:00`);
        const shortLabel = githubShortMonthLabel(date, month.label);
        const label = `${formattedGithubMonthLabel(month.key, month.label)}：${githubContributionCountLabel(month.commits)}`;
        return `
          <button
            class="github-year-month"
            type="button"
            data-contribution-month="${context.escapeHtml(month.key)}"
            aria-pressed="${context.selectedContributionMonth === month.key}"
            aria-label="${context.escapeHtml(label)}"
            title="${context.escapeHtml(label)}"
          >
            <span class="github-year-month-grid" aria-hidden="true">${cells}</span>
            <b>${context.escapeHtml(shortLabel)}</b>
          </button>`;
      }).join("");
      return `
        <section class="github-year-heatmap" aria-labelledby="github-year-heatmap-title">
          <strong id="github-year-heatmap-title">最近 12 个月</strong>
          <div class="github-year-heatmap-scroll">${items}</div>
        </section>`;
    }

    function revealSelectedGithubMonth() {
      const strip = document.querySelector(".github-year-heatmap-scroll");
      const selected = strip?.querySelector('[data-contribution-month][aria-pressed="true"]');
      if (!strip || !selected) return;
      requestAnimationFrame(() => {
        const selectedEnd = selected.offsetLeft + selected.offsetWidth;
        const maximumScroll = Math.max(0, strip.scrollWidth - strip.clientWidth);
        strip.scrollLeft = Math.min(maximumScroll, Math.max(0, selectedEnd - strip.clientWidth + 2));
      });
    }

    function githubContributionCalendar(month) {
      const values = month.levels || [];
      const counts = month.counts || [];
      const firstDay = new Date(`${month.key}-01T00:00:00`).getDay();
      const mondayOffset = (firstDay + 6) % 7;
      const cellCount = Math.ceil((mondayOffset + values.length) / 7) * 7;
      const cells = Array.from({ length: cellCount }, (_, index) => {
        const sourceIndex = index - mondayOffset;
        const active = sourceIndex >= 0 && sourceIndex < values.length;
        if (!active) {
          const adjacentDate = new Date(`${month.key}-01T00:00:00`);
          adjacentDate.setDate(sourceIndex + 1);
          return `<span class="github-calendar-cell level-0 outside-month" aria-hidden="true"><b>${adjacentDate.getDate()}</b></span>`;
        }
        const level = Math.max(0, Math.min(4, Number(values[sourceIndex]) || 0));
        const count = Math.max(0, Number(counts[sourceIndex]) || 0);
        const date = new Date(`${month.key}-${String(sourceIndex + 1).padStart(2, "0")}T00:00:00`);
        const dateLabel = new Intl.DateTimeFormat("zh-CN", {
          month: "long",
          day: "numeric"
        }).format(date);
        const contributionLabel = `${dateLabel}：${githubContributionCountLabel(count)}。`;
        const dateKey = `${month.key}-${String(sourceIndex + 1).padStart(2, "0")}`;
        return `<button class="github-calendar-cell github-calendar-day level-${level}" type="button" data-contribution-date="${dateKey}" aria-pressed="${context.selectedContributionDate === dateKey}" aria-label="${contributionLabel}" data-tooltip="${contributionLabel}"><b>${sourceIndex + 1}</b></button>`;
      }).join("");
      return `
        <div class="github-calendar-shell">
          <div class="github-calendar-weekdays" aria-hidden="true"><span>周一</span><span>周二</span><span>周三</span><span>周四</span><span>周五</span><span>周六</span><span>周日</span></div>
          <div class="github-calendar-grid" aria-label="GitHub ${context.escapeHtml(formattedGithubMonthLabel(month.key, month.label))}贡献记录">${cells}</div>
        </div>`;
    }

    function githubContributionMonths(github) {
      return github.contributionMonths.length
        ? github.contributionMonths
        : [{
            key: new Date().toISOString().slice(0, 7),
            label: github.contributionMonth || "本月",
            commits: github.commitsThisMonth || 0,
            levels: github.contributions30d
          }];
    }

    function githubMonthSummary(month) {
      const counts = Array.isArray(month?.counts) ? month.counts : [];
      const normalizedCounts = counts.map((value) => Math.max(0, Number(value) || 0));
      return {
        contributions: Math.max(0, Number(month?.commits) || 0),
        activeDays: normalizedCounts.filter((count) => count > 0).length,
        peakDaily: normalizedCounts.length ? Math.max(...normalizedCounts) : 0
      };
    }

    function githubContributionFallback(month, dateText = null) {
      const dayIndex = dateText ? Number(dateText.slice(-2)) - 1 : -1;
      const totalCount = dateText
        ? Math.max(0, Number(month.counts?.[dayIndex]) || 0)
        : Math.max(0, Number(month.commits) || 0);
      const label = dateText
        ? new Intl.DateTimeFormat("zh-CN", { month: "long", day: "numeric", year: "numeric" }).format(new Date(`${dateText}T00:00:00`))
        : formattedGithubMonthLabel(month.key, month.label);
      return {
        rangeType: dateText ? "date" : "month",
        rangeKey: dateText || month.key,
        label,
        totalCount,
        repositories: [],
        commitRecordsAvailable: false,
        commitRecordsTruncated: false,
        detailsAvailable: false,
        message: ""
      };
    }

    function githubCommitTimestamp(value) {
      const date = new Date(value);
      if (Number.isNaN(date.getTime())) return "";
      return new Intl.DateTimeFormat("zh-CN", {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
        hour12: false
      }).format(date);
    }

    function renderGithubContributionActivity(detail, { loading = false, error = "" } = {}) {
      const total = Math.max(0, Number(detail?.totalCount) || 0);
      const repositories = Array.isArray(detail?.repositories) ? detail.repositories : [];
      const heading = detail?.rangeType === "date" ? detail.label : detail?.label || "提交详情";
      const summary = loading
        ? `已创建 ${total} 次提交`
        : `已在 ${repositories.length} 个仓库中创建 ${total} 次提交`;
      const selectedRepository = repositories.find((repository) => repository.nameWithOwner === context.selectedContributionRepository)
        || repositories[0]
        || null;
      context.selectedContributionRepository = selectedRepository?.nameWithOwner || null;
      const commits = Array.isArray(selectedRepository?.commits) ? selectedRepository.commits : [];
      const repositoryOptions = repositories.map((repository) => `
        <option value="${context.escapeHtml(repository.nameWithOwner)}" ${repository.nameWithOwner === context.selectedContributionRepository ? "selected" : ""}>
          ${context.escapeHtml(String(repository.nameWithOwner || "Repository").split("/").at(-1))}
        </option>`).join("");
      const commitRows = commits.map((commit) => {
        const sha = String(commit?.sha || "");
        return `
          <li class="github-commit-row">
            <span class="github-commit-icon" aria-hidden="true">${context.previewIcons.commits}</span>
            <div>
              <button type="button" data-open-github-url="${context.escapeHtml(commit?.url || "")}">${context.escapeHtml(commit?.message || "Untitled commit")}</button>
              <p><code>${context.escapeHtml(sha.slice(0, 7))}</code><span>${context.escapeHtml(commit?.author || "Unknown")}</span><time>${context.escapeHtml(githubCommitTimestamp(commit?.committedAt))}</time></p>
            </div>
          </li>`;
      }).join("");
      const message = error || detail?.message || (loading
        ? "正在加载 Git 提交记录…"
        : total === 0
          ? "No commits in this range."
          : !detail?.commitRecordsAvailable
            ? "Git commit records are unavailable. Check the configured GitHub token and try again."
            : commits.length === 0
              ? "No commit records were returned for this repository."
              : "");
      const recordsNote = detail?.commitRecordsTruncated && commits.length
        ? `<small>显示最近 ${commits.length} 条记录</small>`
        : "";
      return `
        <div class="github-contribution-activity-head"><span>提交详情</span><small>${context.escapeHtml(heading)}</small></div>
        <div class="github-contribution-summary">
          <span class="github-contribution-marker">${context.previewIcons.commits}</span>
          <div><strong>${summary}</strong><p>${loading ? "正在加载仓库 Git 历史…" : repositories.length ? "浏览每个仓库的 Git 提交历史。" : context.escapeHtml(message)}</p></div>
        </div>
        <section class="github-commit-records" aria-labelledby="github-commit-records-title">
          <header>
            <div><strong id="github-commit-records-title">Git 提交历史</strong>${recordsNote}</div>
            ${repositoryOptions ? `<select data-github-contribution-repository aria-label="仓库提交历史">${repositoryOptions}</select>` : ""}
          </header>
          ${commitRows ? `<ol>${commitRows}</ol>` : `<p class="github-commit-empty">${context.escapeHtml(message)}</p>`}
        </section>`;
    }

    function relativeGithubPush(value) {
      const timestamp = Date.parse(value);
      if (!Number.isFinite(timestamp)) return "";
      const minutes = Math.max(0, Math.floor((Date.now() - timestamp) / 60_000));
      if (minutes < 1) return "刚刚推送";
      if (minutes < 60) return `${minutes} 分钟前推送`;
      const hours = Math.floor(minutes / 60);
      if (hours < 24) return `${hours} 小时前推送`;
      return `${Math.floor(hours / 24)} 天前推送`;
    }

    function githubRepositoryCards(github) {
      const repositories = github.repositories.length
        ? github.repositories
        : github.project && github.project !== "No public repositories"
          ? [{
              name: github.project,
              fullName: github.project,
              description: "",
              language: github.language,
              stars: github.stars,
              forks: 0,
              url: github.profileUrl,
              pushedAt: "",
              isPrivate: false,
              isFork: false
            }]
          : [];
      const cards = repositories.map((repository) => `
        <article class="github-maintained-repo">
          <div class="github-maintained-repo-heading">
            <button type="button" data-open-github-url="${context.escapeHtml(repository.url)}">
              ${context.previewIcons.repository}<strong>${context.escapeHtml(repository.name)}</strong>
            </button>
            <span class="github-repo-badges">
              ${repository.isPrivate ? "<b>Private</b>" : ""}
              ${repository.isFork ? "<b>Fork</b>" : ""}
            </span>
          </div>
          <p>${context.escapeHtml(repository.description || "暂无描述")}</p>
          <footer>
            <span><i></i>${context.escapeHtml(repository.language)}</span>
            <span>${context.previewIcons.star}${repository.stars}</span>
            <span>${context.previewIcons.commits}${repository.forks}</span>
            <small>${context.escapeHtml(relativeGithubPush(repository.pushedAt))}</small>
          </footer>
        </article>`).join("");
      return `
        <section class="github-maintained-section" aria-labelledby="github-maintained-title">
          <div class="github-maintained-heading">
            <div><strong id="github-maintained-title">维护中的仓库</strong><small>${repositories.length ? "最近推送，非复刻仓库优先" : "最近推送的公开仓库"}</small></div>
            <b>${repositories.length}</b>
          </div>
          ${cards ? `<div class="github-maintained-grid">${cards}</div>` : `<p class="github-maintained-empty">同步 GitHub 以列出维护中的公开仓库。</p>`}
        </section>`;
    }

    async function loadGithubContributionActivity(range, fallback) {
      const key = `${range.date ? "date" : "month"}:${range.date || range.month}`;
      const panel = document.querySelector("#github-contribution-activity");
      if (!panel) return;
      if (context.githubContributionDetailCache.has(key)) {
        panel.innerHTML = renderGithubContributionActivity(context.githubContributionDetailCache.get(key));
        return;
      }
      const requestId = ++context.githubContributionRequestId;
      panel.innerHTML = renderGithubContributionActivity(fallback, { loading: true });
      try {
        const detail = await window.winplate.getGithubContributions(range);
        if (requestId !== context.githubContributionRequestId) return;
        context.rememberGithubContributionDetail(key, detail);
        panel.innerHTML = renderGithubContributionActivity(detail);
      } catch (error) {
        if (requestId !== context.githubContributionRequestId) return;
        panel.innerHTML = renderGithubContributionActivity(fallback, { error: error.message || "Contribution details are unavailable." });
      }
    }

    function githubContent() {
      const github = context.normalizeGithub(context.statusData.github);
      const months = githubContributionMonths(github);
      const selectedIndex = months.findIndex((month) => month.key === context.selectedContributionMonth);
      const monthIndex = selectedIndex >= 0 ? selectedIndex : months.length - 1;
      const selectedMonth = months[monthIndex];
      context.selectedContributionMonth = selectedMonth.key;
      const monthSummary = githubMonthSummary(selectedMonth);
      const contributionFallback = githubContributionFallback(selectedMonth, context.selectedContributionDate);
      const calendarDate = new Date(`${selectedMonth.key}-01T00:00:00`);
      const calendarMonth = githubShortMonthLabel(calendarDate);
      const calendarYear = calendarDate.getFullYear();
      const stateNotice = github.stateMessage
        ? `<div class="github-state-notice state-${github.availability}" role="status">${github.stateMessage}</div>`
        : "";
      return `
        <section class="github-dashboard" data-module-id="github" ${context.moduleHealthAttributes("github")}>
          <div class="github-main-column">
            ${context.modulePageHeader({
              title: "GitHub",
              description: "贡献热力图与近期维护的仓库。",
              className: "github-page-heading",
              actions: `<div class="github-heading-actions">
                <button
                  class="refresh-button module-refresh-button github-refresh-button ${context.githubRefreshInFlight ? "refreshing" : ""}"
                  id="refresh-github"
                  type="button"
                  aria-label="刷新 GitHub 数据"
                  ${context.githubRefreshInFlight ? "disabled" : ""}
                >
                  ${context.refreshIcon}
                  <span>${context.githubRefreshInFlight ? "刷新中" : "刷新"}</span>
                </button>
              </div>`
            })}
            ${stateNotice}
            <div class="github-profile-bar">
              ${context.avatarMarkup(github, "github-profile-avatar")}
              <div class="github-profile-copy">
                <h1>${github.name}</h1>
                <p>${github.username}</p>
              </div>
              <dl class="github-profile-metrics">
                <div><dt>${github.repos}</dt><dd>仓库</dd></div>
                <div><dt>${github.followers}</dt><dd>关注者</dd></div>
                <div><dt>${github.streakDays}</dt><dd>连续天数</dd></div>
                <div><dt>${github.commitsThisMonth}</dt><dd>本月</dd></div>
              </dl>
              <div class="github-profile-actions">
                <div class="github-profile-status">
                  ${context.serviceHealthBadge(context.dashboardServiceHealthKind("github"))}
                </div>
                <div class="github-profile-open"><button class="github-profile-button" type="button" data-open-github>打开 GitHub 主页</button></div>
              </div>
            </div>
            <article class="github-contribution-card">
              <div class="github-card-heading github-contribution-heading">
                <div><span>贡献热力图</span><small>${formattedGithubMonthLabel(selectedMonth.key, selectedMonth.label)}有 ${githubContributionCountLabel(monthSummary.contributions)}</small></div>
                <div class="github-month-navigation">
                  <button type="button" data-month-direction="-1" aria-label="上个月" ${monthIndex === 0 ? "disabled" : ""}>‹</button>
                  <button type="button" data-month-today>本月</button>
                  <button type="button" data-month-direction="1" aria-label="下个月" ${monthIndex === months.length - 1 ? "disabled" : ""}>›</button>
                </div>
              </div>
              ${githubYearHeatmap(months)}
              <div class="github-activity-split"><div class="github-calendar-pane">
                <div class="github-card-heading github-month-calendar-heading">
                  <div><span>${calendarYear}年${calendarMonth}</span><small>${context.selectedContributionDate ? "再次选择高亮日期以返回整月" : "选择日期查看提交详情"}</small></div>
                  <div class="github-calendar-title"><div class="github-calendar-period"><strong>${calendarMonth}</strong><b>${calendarYear}年</b></div></div>
                </div>
                ${githubContributionCalendar(selectedMonth)}
                <div class="github-calendar-stats">
                  <div><strong>${monthSummary.contributions}</strong><span>贡献</span></div>
                  <div><strong>${monthSummary.activeDays}</strong><span>活跃天数</span></div>
                  <div><strong>${monthSummary.peakDaily}</strong><span>单日最佳</span></div>
                  <div><strong>${github.streakDays}</strong><span>连续天数</span></div>
                </div>
              </div><aside class="github-contribution-activity" id="github-contribution-activity">${renderGithubContributionActivity(contributionFallback, { loading: true })}</aside></div>
            </article>
            ${githubRepositoryCards(github)}
          </div>
        </section>`;
    }
    return { formattedGithubMonthLabel, githubShortMonthLabel, githubContributionCountLabel, githubYearHeatmap, revealSelectedGithubMonth, githubContributionCalendar, githubContributionMonths, githubMonthSummary, githubContributionFallback, githubCommitTimestamp, renderGithubContributionActivity, relativeGithubPush, githubRepositoryCards, loadGithubContributionActivity, githubContent };
  }
  return { createGithubView };
});
