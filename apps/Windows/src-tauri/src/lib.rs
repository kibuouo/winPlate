pub mod commands;
pub mod shortcut;
pub mod state;
pub mod tray;
pub mod windows;

use std::sync::{Arc, Mutex, RwLock};

use tauri::{Emitter, Manager};
use winplate_health_sync::{ensure_current_exe_firewall_rule, HealthSyncConfig, HealthSyncServer};
use winplate_local_api::{
    bind_local_listener, resolve_backend_port, serve_router, ConfigProvider, Database,
    ImapMailTransport, LocalApiService, ReqwestGitHubTransport, ReqwestWeatherTransport,
    SystemClock,
};
use winplate_monitors::{AntigravityMonitor, CodexMonitor, DeepSeekMonitor, NetworkSpeedMonitor};
use winplate_settings::app_settings::{default_settings, read_settings};
use winplate_settings::{ServiceSettingsManager, WinPlatePaths};

use crate::state::{AppState, DesktopConfigProvider, ResponseCache, WeatherOperations};
use crate::windows::WindowManager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let wm = app.state::<WindowManager>();
            wm.request_activation(app, None);
        }))
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            let app_handle = app.handle().clone();
            let window_manager = WindowManager::new();
            app.manage(window_manager);

            if let Err(err) = shortcut::register_windows_desktop_app() {
                tracing::warn!("WinPlate desktop app registration skipped: {err}");
            }

            let paths = Arc::new(
                WinPlatePaths::resolve().map_err(|e| format!("Failed to resolve data dir: {e}"))?,
            );
            paths
                .ensure_data_dir()
                .map_err(|e| format!("Failed to create data dir: {e}"))?;

            let service_settings = Arc::new(ServiceSettingsManager::new((*paths).clone()));
            let startup_report = service_settings.load_for_startup();
            for warning in startup_report.warnings {
                tracing::warn!("{warning}");
            }

            let initial_app_settings = match read_settings(paths.data_dir()) {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!("Failed to read settings.json, using defaults: {err}");
                    default_settings()
                }
            };
            let initial_theme = initial_app_settings.appearance.theme.clone();
            let app_settings = Arc::new(RwLock::new(initial_app_settings));
            let github_username_override = Arc::new(RwLock::new(None));

            let config: Arc<dyn ConfigProvider> = Arc::new(DesktopConfigProvider::new(
                (*paths).clone(),
                Arc::clone(&service_settings),
                Arc::clone(&github_username_override),
            ));
            let db = Database::new(paths.db_path());
            let clock = Arc::new(SystemClock);
            let mail_transport = Arc::new(ImapMailTransport);
            let weather_transport = Arc::new(
                ReqwestWeatherTransport::new()
                    .map_err(|e| format!("QWeather HTTP init failed: {e}"))?,
            );
            let github_transport = Arc::new(
                ReqwestGitHubTransport::new()
                    .map_err(|e| format!("GitHub HTTP init failed: {e}"))?,
            );

            let local_api = Arc::new(LocalApiService::with_dependencies(
                db,
                config,
                clock,
                mail_transport,
                weather_transport,
                github_transport,
            ));
            local_api
                .startup()
                .map_err(|e| format!("LocalApiService startup failed: {e}"))?;

            let caches = Arc::new(ResponseCache::new());
            let weather_api = Arc::clone(&local_api);
            let weather_ops = Arc::new(WeatherOperations::new(
                Arc::clone(&caches),
                Arc::new(move || weather_api.weather.clear_cache()),
            ));

            let health_sync_holder: Arc<Mutex<Option<Arc<HealthSyncServer>>>> =
                Arc::new(Mutex::new(None));

            let state = AppState {
                paths: Arc::clone(&paths),
                service_settings,
                app_settings,
                github_username_override,
                local_api: Arc::clone(&local_api),
                health_sync: Arc::clone(&health_sync_holder),
                codex: Arc::new(CodexMonitor::new()),
                antigravity: Arc::new(AntigravityMonitor::new()),
                deepseek: Arc::new(DeepSeekMonitor::new()),
                network_speed: Arc::new(NetworkSpeedMonitor::new()),
                caches,
                weather_ops,
            };
            app.manage(state);

            // Spawn loopback Axum :8765 server
            let local_api_http = Arc::clone(&local_api);
            tauri::async_runtime::spawn(async move {
                let port = resolve_backend_port();
                match bind_local_listener(port).await {
                    Ok(listener) => {
                        tracing::info!("WinPlate loopback local-api listening on 127.0.0.1:{port}");
                        if let Err(err) = serve_router(listener, local_api_http).await {
                            tracing::error!("WinPlate local-api HTTP server exited: {err}");
                        }
                    }
                    Err(err) => {
                        tracing::error!("Failed to bind local-api loopback port {port}: {err}");
                    }
                }
            });

            // Forward debounced NotificationSummaryService updates to renderer
            let mut digest_rx = local_api.summary_service.subscribe();
            let app_digest = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    match digest_rx.recv().await {
                        Ok(snapshot) => {
                            let _ = app_digest.emit("notification:digest-updated", &snapshot);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            // Start HealthSyncServer (:8766) + Windows Firewall setup + health:refresh emitter
            let paths_health = Arc::clone(&paths);
            let app_health = app_handle.clone();
            let holder_health = Arc::clone(&health_sync_holder);
            tauri::async_runtime::spawn(async move {
                match HealthSyncConfig::from_paths(&paths_health) {
                    Ok(cfg) => match HealthSyncServer::new(cfg) {
                        Ok(server) => {
                            let server = Arc::new(server);
                            match server.start().await {
                                Ok(initial_status) => {
                                    {
                                        let mut guard = holder_health
                                            .lock()
                                            .unwrap_or_else(|p| p.into_inner());
                                        *guard = Some(Arc::clone(&server));
                                    }
                                    let _ = app_health.emit("health:refresh", &initial_status);

                                    let mut health_rx = server.subscribe();
                                    let app_health_rx = app_health.clone();
                                    tauri::async_runtime::spawn(async move {
                                        loop {
                                            match health_rx.recv().await {
                                                Ok(status) => {
                                                    let _ = app_health_rx
                                                        .emit("health:refresh", &status);
                                                }
                                                Err(
                                                    tokio::sync::broadcast::error::RecvError::Lagged(_),
                                                ) => continue,
                                                Err(
                                                    tokio::sync::broadcast::error::RecvError::Closed,
                                                ) => break,
                                            }
                                        }
                                    });

                                    let fw = ensure_current_exe_firewall_rule(server.bound_port())
                                        .await;
                                    if !fw.applied && fw.reason != "unsupported-platform" {
                                        tracing::warn!(
                                            "Windows health sync firewall rule was not applied: {}",
                                            fw.reason
                                        );
                                    }
                                }
                                Err(err) => {
                                    tracing::error!("HealthSyncServer start failed: {err}");
                                }
                            }
                        }
                        Err(err) => {
                            tracing::error!("HealthSyncServer init failed: {err}");
                        }
                    },
                    Err(err) => {
                        tracing::error!("HealthSyncConfig load failed: {err}");
                    }
                }
            });

            windows::create_main_window(&app_handle, &initial_theme);
            let wm = app_handle.state::<WindowManager>();
            wm.mark_activation_ready(&app_handle);

            windows::create_floating_window(&app_handle);
            let tray = tray::create_app_tray(&app_handle)?;
            app.manage(tray);

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::window_show_main,
            commands::settings_get,
            commands::settings_save,
            commands::appearance_get_settings,
            commands::appearance_save_settings,
            commands::github_open_profile,
            commands::github_refresh,
            commands::github_get_contributions,
            commands::status_get,
            commands::health_sync_get_status,
            commands::health_sync_publish_desktop_status,
            commands::network_speed,
            commands::weather_set_location,
            commands::weather_search_locations,
            commands::weather_set_manual_location,
            commands::weather_refresh,
            commands::weather_get_settings,
            commands::weather_save_settings,
            commands::weather_get_usage,
            commands::weather_get_alerts,
            commands::weather_refresh_official_usage,
            commands::weather_refresh_alerts,
            commands::mail_get_settings,
            commands::mail_save_settings,
            commands::mail_get_outline,
            commands::mail_refresh,
            commands::mail_connect,
            commands::mail_get_message,
            commands::email_read_message,
            commands::mail_mark_all_read,
            commands::mail_mark_unread,
            commands::mail_open,
            commands::notifications_get,
            commands::notification_get_digest,
            commands::notifications_get_detail,
            commands::notifications_navigate,
            commands::notifications_copy,
            commands::notifications_mark_read,
            commands::notifications_mark_read_many,
            commands::notifications_mark_all_read,
            commands::notifications_clear,
            commands::notifications_clear_read,
            commands::notifications_push_test,
            commands::codex_usage,
            commands::codex_token_usage,
            commands::antigravity_usage,
            commands::antigravity_token_usage,
            commands::deepseek_get_settings,
            commands::deepseek_save_settings,
            commands::deepseek_usage,
            commands::window_set_theme,
            commands::window_minimize,
            commands::window_toggle_maximize,
            commands::window_close,
            commands::floating_set_pinned,
            commands::floating_pin_interactive,
            commands::floating_restore_capsule,
            commands::tooltip_show,
            commands::tooltip_hide,
        ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building WinPlate Tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            let wm = app_handle.state::<WindowManager>();
            if !wm.is_quitting() {
                api.prevent_exit();
            }
        }
    });
}
