"""Domain transformations independent of API routing and persistence."""
from __future__ import annotations



def build_weather_wind_phrase(wind_direction: str, wind_scale: str) -> str:
    direction = str(wind_direction or "").strip()
    scale = str(wind_scale or "").strip()
    if direction and scale:
        return f"{direction}{scale}级"
    if direction:
        return direction
    if scale:
        return f"{scale}级风"
    return ""


def build_weather_notice(
    day_condition: str,
    night_condition: str,
    precipitation: float,
    precipitation_probability: int | None,
    humidity: int,
    visibility: int,
) -> str:
    combined_condition = f"{day_condition} {night_condition}".strip()
    wet_keywords = ("雨", "雪", "雷", "冰雹")
    has_wet_weather = any(keyword in combined_condition for keyword in wet_keywords)
    if has_wet_weather or precipitation >= 0.2 or (precipitation_probability is not None and precipitation_probability >= 50):
        return "出门记得带伞"
    if humidity >= 85:
        return "空气湿润"
    if humidity <= 35:
        return "空气偏干"
    if visibility >= 15:
        return "视野比较通透"
    return ""


def build_weather_summary(
    temperature: int,
    feels_like: int,
    day_condition: str,
    night_condition: str,
    wind_direction: str,
    wind_scale: str,
    precipitation: float,
    precipitation_probability: int | None,
    humidity: int,
    visibility: int,
) -> str:
    summary_parts = []
    if day_condition and night_condition:
        summary_parts.append(f"今天白天{day_condition}，夜晚{night_condition}")
    elif day_condition:
        summary_parts.append(f"今天白天{day_condition}")
    elif night_condition:
        summary_parts.append(f"今天夜晚{night_condition}")
    summary_parts.append(f"现在{temperature}°")
    if abs(feels_like - temperature) >= 3:
        trend = "会更闷热一些" if feels_like > temperature else "会更凉一些"
        summary_parts.append(f"体感{feels_like}°，{trend}")
    else:
        summary_parts.append(f"体感{feels_like}°")
    wind_phrase = build_weather_wind_phrase(wind_direction, wind_scale)
    if wind_phrase:
        summary_parts.append(wind_phrase)
    notice = build_weather_notice(
        day_condition,
        night_condition,
        precipitation,
        precipitation_probability,
        humidity,
        visibility,
    )
    if notice:
        summary_parts.append(notice)
    return "，".join(summary_parts) + "。"
