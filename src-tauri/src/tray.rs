//! macOS 原生菜单栏 Tray 动态渲染（健康状态环 + 今日实时费用/命中率）与 Popover 贴顶定位。

use neji_core::config::TrayDisplayMetric;
use neji_core::control::RuntimeMetadata;
use neji_core::types::{TodaySummary, TrayHealth};
use std::path::PathBuf;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, PhysicalPosition, Rect, Runtime};

pub const TRAY_ID: &str = "neji-tray";

/// 动态绘制 36×36 Retina 精密同心环状态图标（随健康态实时切换绿/红/橙/灰）。
pub fn render_tray_icon(health: TrayHealth) -> Image<'static> {
    let size: u32 = 36;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let cx = (size as f32 - 1.0) / 2.0;
    let cy = cx;

    let accent: [u8; 4] = match health {
        TrayHealth::Healthy => [45, 212, 143, 255],
        TrayHealth::Miss => [242, 92, 92, 255],
        TrayHealth::Warning | TrayHealth::Tripped => [240, 164, 59, 255],
        TrayHealth::Idle => [154, 164, 184, 255],
    };
    let ring: [u8; 4] = [235, 240, 248, 235];

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let px = if (dist - 14.5).abs() <= 1.7 {
                ring
            } else if (dist - 9.2).abs() <= 1.4 || dist <= 4.2 {
                accent
            } else if dy.abs() <= 0.9 && dist <= 13.5 {
                [accent[0], accent[1], accent[2], 185]
            } else {
                [0, 0, 0, 0]
            };
            let idx = ((y * size + x) * 4) as usize;
            rgba[idx..idx + 4].copy_from_slice(&px);
        }
    }

    Image::new_owned(rgba, size, size)
}

/// 格式化菜单栏标题文字（如 `$0.38` 或 `92%`）。
pub fn format_tray_title(today: &TodaySummary, metric: TrayDisplayMetric) -> String {
    if today.turn_count == 0 {
        return "Neji".to_string();
    }
    match metric {
        TrayDisplayMetric::TodayCost => {
            if today.actual_cost_usd >= 1.0 {
                format!("${:.2}", today.actual_cost_usd)
            } else {
                format!("${:.3}", today.actual_cost_usd)
            }
        }
        TrayDisplayMetric::HitRate => {
            format!("{}%", (today.cache_hit_ratio * 100.0).round() as u32)
        }
    }
}

/// 更新顶部菜单栏图标与实时文字。
pub fn update_tray<R: Runtime>(
    app: &AppHandle<R>,
    today: &TodaySummary,
    metric: TrayDisplayMetric,
) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(render_tray_icon(today.health)));
        let _ = tray.set_title(Some(format_tray_title(today, metric)));
    }
}

/// 初始化顶部菜单栏图标、右键菜单与 Popover 贴顶切换逻辑。
pub fn setup_tray<R: Runtime>(
    app: &AppHandle<R>,
    runtime_path: PathBuf,
) -> tauri::Result<()> {
    let show_popover = MenuItem::with_id(app, "show_popover", "Show Oscilloscope", true, None::<&str>)?;
    let open_main = MenuItem::with_id(app, "open_main", "Open Inspector", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Neji", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_popover, &open_main, &quit])?;

    let rt_for_quit = runtime_path.clone();
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(render_tray_icon(TrayHealth::Idle))
        .title("Neji")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show_popover" => {
                toggle_popover(app, None);
            }
            "open_main" => {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
            "quit" => {
                RuntimeMetadata::remove_if_owned(&rt_for_quit, std::process::id());
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                toggle_popover(tray.app_handle(), Some(rect));
            }
        })
        .build(app)?;

    Ok(())
}

/// 切换 420×540 Popover 示波器窗口的显示/隐藏，并在有 Tray 坐标时精准贴顶居中。
pub fn toggle_popover<R: Runtime>(app: &AppHandle<R>, tray_rect: Option<Rect>) {
    let Some(pop) = app.get_webview_window("popover") else {
        return;
    };
    if pop.is_visible().unwrap_or(false) {
        let _ = pop.hide();
        return;
    }

    if let Some(rect) = tray_rect {
        if let Ok(pop_size) = pop.outer_size() {
            let (rx, ry) = match rect.position {
                tauri::Position::Physical(p) => (p.x, p.y),
                tauri::Position::Logical(p) => (p.x as i32, p.y as i32),
            };
            let (rw, rh) = match rect.size {
                tauri::Size::Physical(s) => (s.width as i32, s.height as i32),
                tauri::Size::Logical(s) => (s.width as i32, s.height as i32),
            };
            let x = (rx + rw / 2 - (pop_size.width as i32) / 2).max(12);
            let y = ry + rh + 6;
            let _ = pop.set_position(PhysicalPosition::new(x, y));
        }
    }

    let _ = pop.show();
    let _ = pop.set_focus();
}
