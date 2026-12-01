"""Domain transformations independent of API routing and persistence."""
from __future__ import annotations

from calendar import monthrange
from datetime import datetime, timezone


def contribution_level(count: int) -> int:
    if count <= 0:
        return 0
    if count == 1:
        return 1
    if count <= 3:
        return 2
    if count <= 6:
        return 3
    return 4


def month_key(value: datetime) -> str:
    return value.strftime("%Y-%m")


def previous_month(year: int, month: int) -> tuple[int, int]:
    return (year - 1, 12) if month == 1 else (year, month - 1)


def contribution_window_start(now: datetime) -> datetime:
    year, month = now.year, now.month
    for _ in range(11):
        year, month = previous_month(year, month)
    return datetime(year, month, 1, tzinfo=timezone.utc)


def build_github_contribution_summary(contribution_days: dict[str, int], now: datetime) -> dict:
    daily_counts = [0] * 30
    monthly_counts: dict[str, list[int]] = {}
    monthly_commits: dict[str, int] = {}
    year, month = now.year, now.month
    for _ in range(12):
        key = f"{year:04d}-{month:02d}"
        monthly_counts[key] = [0] * monthrange(year, month)[1]
        monthly_commits[key] = 0
        year, month = previous_month(year, month)

    for date_text, count in contribution_days.items():
        try:
            created_at = datetime.fromisoformat(date_text).replace(tzinfo=timezone.utc)
        except (TypeError, ValueError):
            continue
        days_ago = (now.date() - created_at.date()).days
        if 0 <= days_ago < 30:
            daily_counts[29 - days_ago] = count
        key = month_key(created_at)
        if key in monthly_counts:
            monthly_counts[key][created_at.day - 1] = count
            monthly_commits[key] += count

    streak_days = 0
    for count in reversed(daily_counts):
        if count == 0:
            break
        streak_days += 1

    contribution_months = [
        {
            "key": key,
            "label": datetime.strptime(key, "%Y-%m").strftime("%B %Y"),
            "commits": monthly_commits[key],
            "counts": counts,
            "levels": [contribution_level(count) for count in counts],
        }
        for key, counts in reversed(monthly_counts.items())
    ]
    current_month = contribution_months[-1]
    return {
        "commitsThisMonth": current_month["commits"],
        "streakDays": streak_days,
        "contributions30d": [contribution_level(count) for count in daily_counts],
        "contributionMonth": now.strftime("%B"),
        "contributionMonths": contribution_months,
    }


def map_github_commit_record(item: object, repository_name: str) -> dict | None:
    if not isinstance(item, dict):
        return None
    commit = item.get("commit")
    if not isinstance(commit, dict):
        return None
    sha = item.get("sha")
    message = commit.get("message")
    commit_author = commit.get("author") if isinstance(commit.get("author"), dict) else {}
    github_author = item.get("author") if isinstance(item.get("author"), dict) else {}
    committed_at = commit_author.get("date")
    url = item.get("html_url")
    if not isinstance(sha, str) or not sha.strip() or not isinstance(message, str):
        return None
    title = message.splitlines()[0].strip()
    if not title:
        return None
    author = github_author.get("login") or commit_author.get("name") or "Unknown"
    return {
        "sha": sha.strip(),
        "message": title,
        "author": str(author),
        "committedAt": committed_at if isinstance(committed_at, str) else "",
        "url": url if isinstance(url, str) else "",
        "repository": repository_name,
    }


def map_github_repository(repository: object) -> dict | None:
    if not isinstance(repository, dict):
        return None
    name = repository.get("name")
    if not isinstance(name, str) or not name.strip():
        return None
    full_name = repository.get("full_name")
    description = repository.get("description")
    language = repository.get("language")
    stars = repository.get("stargazers_count")
    forks = repository.get("forks_count")
    url = repository.get("html_url")
    pushed_at = repository.get("pushed_at")
    return {
        "name": name.strip(),
        "fullName": full_name.strip() if isinstance(full_name, str) and full_name.strip() else name.strip(),
        "description": description.strip() if isinstance(description, str) else "",
        "language": language if isinstance(language, str) and language.strip() else "Unknown",
        "stars": max(0, int(stars)) if isinstance(stars, int) else 0,
        "forks": max(0, int(forks)) if isinstance(forks, int) else 0,
        "url": url if isinstance(url, str) else "",
        "pushedAt": pushed_at if isinstance(pushed_at, str) else "",
        "isPrivate": bool(repository.get("private")),
        "isFork": bool(repository.get("fork")),
    }


def curated_github_repositories(repositories: list) -> list[dict]:
    """Prefer recently pushed non-fork repos the user maintains; fill with forks if needed."""
    owned: list[dict] = []
    forks: list[dict] = []
    for repository in repositories:
        mapped = map_github_repository(repository)
        if mapped is None:
            continue
        if mapped["isFork"]:
            forks.append(mapped)
        else:
            owned.append(mapped)
    selected = owned + forks
    return selected[:12]
