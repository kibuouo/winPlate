use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::AppHandle;

use crate::windows;

pub const TRAY_ID: &str = "winplate-tray";
const MENU_SHOW_MAIN: &str = "tray_show_main";
const MENU_SHOW_FLOATING: &str = "tray_show_floating";
const MENU_HIDE_FLOATING: &str = "tray_hide_floating";
const MENU_QUIT: &str = "tray_quit";

pub fn create_app_tray(app: &AppHandle) -> tauri::Result<TrayIcon> {
    let show_main = MenuItem::with_id(app, MENU_SHOW_MAIN, "打开 WinPlate", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let show_floating = MenuItem::with_id(app, MENU_SHOW_FLOATING, "显示浮窗", true, None::<&str>)?;
    let hide_floating = MenuItem::with_id(app, MENU_HIDE_FLOATING, "隐藏浮窗", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, MENU_QUIT, "退出", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show_main,
            &sep1,
            &show_floating,
            &hide_floating,
            &sep2,
            &quit,
        ],
    )?;

    let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("WinPlate")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW_MAIN => windows::show_main_window(app, None),
            MENU_SHOW_FLOATING => windows::show_floating_window(app),
            MENU_HIDE_FLOATING => windows::hide_floating_window(app),
            MENU_QUIT => windows::quit_application(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = event
            {
                windows::show_main_window(tray.app_handle(), None);
            }
        })
        .build(app)
}
