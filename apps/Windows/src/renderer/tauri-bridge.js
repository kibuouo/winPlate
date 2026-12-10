(function initTauriBridge(globalScope, factory) {
  const api = factory();
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  if (globalScope) {
    api.installTauriBridge(globalScope);
  }
})(typeof window !== "undefined" ? window : globalThis, () => {
  const COMMAND_MAP = Object.freeze({
    showMainWindow: Object.freeze({
      command: "window_show_main",
      args: (section = "Dashboard") => ({ section })
    }),
    getSettings: Object.freeze({ command: "settings_get" }),
    saveSettings: Object.freeze({
      command: "settings_save",
      args: (settings) => ({ settings })
    }),
    openGithubProfile: Object.freeze({
      command: "github_open_profile",
      args: (url) => ({ url })
    }),
    refreshGithub: Object.freeze({ command: "github_refresh" }),
    getGithubContributions: Object.freeze({
      command: "github_get_contributions",
      args: (range) => ({ range })
    }),
    getStatus: Object.freeze({
      command: "status_get",
      args: (options = {}) => ({ options })
    }),
    getHealthSyncStatus: Object.freeze({ command: "health_sync_get_status" }),
    publishDesktopStatus: Object.freeze({
      command: "health_sync_publish_desktop_status",
      args: (payload) => ({ payload })
    }),
    getNetworkSpeed: Object.freeze({ command: "network_speed" }),
    setWeatherLocation: Object.freeze({
      command: "weather_set_location",
      args: (location) => ({ location })
    }),
    searchWeatherLocations: Object.freeze({
      command: "weather_search_locations",
      args: (query) => ({ query })
    }),
    setManualWeatherLocation: Object.freeze({
      command: "weather_set_manual_location",
      args: (location) => ({ location })
    }),
    refreshWeather: Object.freeze({ command: "weather_refresh" }),
    getWeatherSettings: Object.freeze({ command: "weather_get_settings" }),
    saveWeatherSettings: Object.freeze({
      command: "weather_save_settings",
      args: (settings) => ({ settings })
    }),
    getQWeatherUsage: Object.freeze({ command: "weather_get_usage" }),
    getQWeatherAlerts: Object.freeze({ command: "weather_get_alerts" }),
    refreshQWeatherOfficialStats: Object.freeze({ command: "weather_refresh_official_usage" }),
    refreshQWeatherAlerts: Object.freeze({ command: "weather_refresh_alerts" }),
    getMailSettings: Object.freeze({ command: "mail_get_settings" }),
    saveMailSettings: Object.freeze({
      command: "mail_save_settings",
      args: (settings) => ({ settings })
    }),
    getMailOutline: Object.freeze({ command: "mail_get_outline" }),
    refreshMailOutline: Object.freeze({ command: "mail_refresh" }),
    connectMail: Object.freeze({ command: "mail_connect" }),
    getMailMessage: Object.freeze({
      command: "mail_get_message",
      args: (uid) => ({ uid })
    }),
    "email:read-message": Object.freeze({
      command: "email_read_message",
      args: (uid) => ({ uid })
    }),
    markAllMailRead: Object.freeze({ command: "mail_mark_all_read" }),
    markMailUnread: Object.freeze({
      command: "mail_mark_unread",
      args: (uid) => ({ uid })
    }),
    openMail: Object.freeze({ command: "mail_open" }),
    getNotifications: Object.freeze({
      command: "notifications_get",
      args: (options = {}) => ({ options })
    }),
    getNotificationDigest: Object.freeze({ command: "notification_get_digest" }),
    getNotificationDetail: Object.freeze({
      command: "notifications_get_detail",
      args: (id) => ({ id })
    }),
    navigateNotification: Object.freeze({
      command: "notifications_navigate",
      args: (action) => ({ action })
    }),
    copyNotificationText: Object.freeze({
      command: "notifications_copy",
      args: (text) => ({ text })
    }),
    markNotificationRead: Object.freeze({
      command: "notifications_mark_read",
      args: (id) => ({ id })
    }),
    markNotificationsRead: Object.freeze({
      command: "notifications_mark_read_many",
      args: (ids) => ({ ids })
    }),
    markAllNotificationsRead: Object.freeze({ command: "notifications_mark_all_read" }),
    clearNotifications: Object.freeze({ command: "notifications_clear" }),
    clearReadNotifications: Object.freeze({ command: "notifications_clear_read" }),
    pushTestNotification: Object.freeze({ command: "notifications_push_test" }),
    getAppearanceSettings: Object.freeze({ command: "appearance_get_settings" }),
    saveAppearanceSettings: Object.freeze({
      command: "appearance_save_settings",
      args: (settings) => ({ settings })
    }),
    getCodexUsage: Object.freeze({
      command: "codex_usage",
      args: (options = {}) => ({ options })
    }),
    getCodexTokenUsage: Object.freeze({
      command: "codex_token_usage",
      args: (options = {}) => ({ options })
    }),
    getAntigravityUsage: Object.freeze({
      command: "antigravity_usage",
      args: (options = {}) => ({ options })
    }),
    getAntigravityTokenUsage: Object.freeze({
      command: "antigravity_token_usage",
      args: (options = {}) => ({ options })
    }),
    getDeepSeekSettings: Object.freeze({ command: "deepseek_get_settings" }),
    saveDeepSeekSettings: Object.freeze({
      command: "deepseek_save_settings",
      args: (settings) => ({ settings })
    }),
    getDeepSeekUsage: Object.freeze({
      command: "deepseek_usage",
      args: (options = {}) => ({ options })
    }),
    setWindowTheme: Object.freeze({
      command: "window_set_theme",
      args: (theme) => ({ theme })
    }),
    minimizeWindow: Object.freeze({ command: "window_minimize" }),
    toggleMaximizeWindow: Object.freeze({ command: "window_toggle_maximize" }),
    closeWindow: Object.freeze({ command: "window_close" }),
    setFloatingPinned: Object.freeze({
      command: "floating_set_pinned",
      args: (value) => ({ value })
    }),
    setFloatingPinInteractive: Object.freeze({
      command: "floating_pin_interactive",
      args: (value) => ({ value })
    }),
    restoreFloatingCapsule: Object.freeze({ command: "floating_restore_capsule" }),
    showTooltip: Object.freeze({
      command: "tooltip_show",
      args: (payload) => ({ payload })
    }),
    hideTooltip: Object.freeze({
      command: "tooltip_hide",
      args: (payload = null) => ({ payload })
    })
  });

  const EVENT_MAP = Object.freeze({
    onSettingsUpdated: "settings:updated",
    onNavigate: "main:navigate",
    onStatusRefresh: "status:refresh",
    onHealthSyncUpdated: "health:refresh",
    onNotificationDigestUpdated: "notification:digest-updated",
    onMaximizedChange: "window:maximized",
    onFloatingDockState: "floating:dock-state",
    onTooltipUpdate: "tooltip:update"
  });

  function createEventSubscriber(listen, eventName) {
    return (callback) => {
      if (typeof callback !== "function") {
        throw new TypeError(`Expected callback function for event "${eventName}"`);
      }
      if (typeof listen !== "function") {
        return () => {};
      }
      let active = true;
      let unlistenFn = null;
      const pending = Promise.resolve(
        listen(eventName, (event) => {
          if (!active) return;
          callback(event?.payload);
        })
      ).then((fn) => {
        if (!active) {
          if (typeof fn === "function") fn();
          return null;
        }
        unlistenFn = typeof fn === "function" ? fn : null;
        return unlistenFn;
      }).catch((error) => {
        console.warn(`Failed to subscribe to Tauri event "${eventName}":`, error);
        return null;
      });

      return () => {
        if (!active) return Promise.resolve();
        active = false;
        if (typeof unlistenFn === "function") {
          const fn = unlistenFn;
          unlistenFn = null;
          return Promise.resolve(fn());
        }
        return pending.then((fn) => {
          if (typeof fn === "function") return fn();
          return undefined;
        });
      };
    };
  }

  function createTauriBridge(tauriApi) {
    const invoke = tauriApi?.core?.invoke;
    if (typeof invoke !== "function") {
      throw new Error("Tauri core.invoke API is required to create the WinPlate bridge.");
    }
    const listen = tauriApi?.event?.listen;

    const bridge = {
      platform: "win32"
    };

    for (const [methodName, spec] of Object.entries(COMMAND_MAP)) {
      bridge[methodName] = typeof spec.args === "function"
        ? (...inputArgs) => invoke(spec.command, spec.args(...inputArgs))
        : () => invoke(spec.command);
    }

    for (const [methodName, eventName] of Object.entries(EVENT_MAP)) {
      bridge[methodName] = createEventSubscriber(listen, eventName);
    }

    Object.defineProperty(bridge, "runtime", {
      value: "tauri",
      enumerable: false,
      configurable: false,
      writable: false
    });

    return Object.freeze(bridge);
  }

  function installTauriBridge(scope = globalThis) {
    if (!scope || scope.winplate) return scope?.winplate || null;
    const tauriApi = scope.__TAURI__;
    if (typeof tauriApi?.core?.invoke !== "function") return null;
    scope.winplate = createTauriBridge(tauriApi);
    return scope.winplate;
  }

  return Object.freeze({
    COMMAND_MAP,
    EVENT_MAP,
    createTauriBridge,
    installTauriBridge
  });
});
