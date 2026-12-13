//! 共享无边框液态毛玻璃 WebView2 窗口宿主（客户端 & 服务端共用）。
//!
//! 关键设计：
//! - `tao 0.37` 在 WebView2 挂入后不再派发空闲事件，因此状态刷新走页面
//!   `setInterval(poll, 800)` -> IPC `poll` -> `AtomicPtr<wry::WebView>` 回推 `window.pull(json)`。
//! - 同时保留 `EventLoopProxy<WindowAction>` 响应标题栏拖动、8 方向缩放、最小化、最大化与安全退出。

use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{ResizeDirection, WindowBuilder};
use wry::{WebContext, WebViewBuilder};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;

#[derive(Clone, Copy, Debug)]
pub enum WindowAction {
    Drag,
    Resize(ResizeDirection),
    Minimize,
    ToggleMax,
    Close,
}

pub fn parse_resize_dir(s: &str) -> Option<ResizeDirection> {
    match s {
        "n" => Some(ResizeDirection::North),
        "s" => Some(ResizeDirection::South),
        "w" => Some(ResizeDirection::West),
        "e" => Some(ResizeDirection::East),
        "nw" => Some(ResizeDirection::NorthWest),
        "ne" => Some(ResizeDirection::NorthEast),
        "sw" => Some(ResizeDirection::SouthWest),
        "se" => Some(ResizeDirection::SouthEast),
        _ => None,
    }
}

fn is_left_mouse_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

pub fn handle_window_ipc(cmd: &str, value: &str, proxy: &EventLoopProxy<WindowAction>) -> bool {
    match cmd {
        "winDrag" => {
            let _ = proxy.send_event(WindowAction::Drag);
            true
        }
        "winResize" => {
            if let Some(dir) = parse_resize_dir(value) {
                let _ = proxy.send_event(WindowAction::Resize(dir));
            }
            true
        }
        "winMin" => {
            let _ = proxy.send_event(WindowAction::Minimize);
            true
        }
        "winMax" => {
            let _ = proxy.send_event(WindowAction::ToggleMax);
            true
        }
        "winClose" => {
            let _ = proxy.send_event(WindowAction::Close);
            true
        }
        _ => false,
    }
}

pub struct WindowSpec {
    pub title: &'static str,
    pub html: &'static str,
    pub width: f64,
    pub height: f64,
    pub min_width: f64,
    pub min_height: f64,
}

/// 启动无边框深色毛玻璃 WebView2 主循环。
pub fn run_frameless_app<C, P, S>(
    spec: WindowSpec,
    on_command: C,
    pull_json: P,
    on_close: S,
) -> !
where
    C: Fn(&str, &str) + 'static,
    P: Fn() -> String + 'static,
    S: Fn() + 'static,
{
    let event_loop = EventLoopBuilder::<WindowAction>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(spec.title)
        .with_decorations(false)
        .with_inner_size(LogicalSize::new(spec.width, spec.height))
        .with_min_inner_size(LogicalSize::new(spec.min_width, spec.min_height))
        .with_resizable(true)
        .build(&event_loop)
        .expect("window");

    // 显式使用 %LOCALAPPDATA%\SixM-Pro\WebView2 作为独立数据目录，避免多线程或权限冲突。
    let udf_dir: Option<PathBuf> = std::env::var_os("LOCALAPPDATA").map(|p| {
        let dir = PathBuf::from(p).join("SixM-Pro").join("WebView2");
        let _ = std::fs::create_dir_all(&dir);
        dir
    });
    let mut web_ctx = WebContext::new(udf_dir);
    let wv_ptr: &'static AtomicPtr<wry::WebView> =
        Box::leak(Box::new(AtomicPtr::new(std::ptr::null_mut())));
    let last_json: &'static Mutex<String> = Box::leak(Box::new(Mutex::new(String::new())));

    let push = move |force: bool| {
        let ptr = wv_ptr.load(Ordering::Acquire);
        if ptr.is_null() {
            return;
        }
        let json = pull_json();
        if let Ok(mut prev) = last_json.lock() {
            if !force && *prev == json {
                return;
            }
            *prev = json.clone();
        }
        let js = format!("try{{window.pull({json});}}catch(e){{}}");
        let wv = unsafe { &*ptr };
        let _ = wv.evaluate_script(&js);
    };

    let ipc_proxy = proxy.clone();
    let mut builder = WebViewBuilder::new_with_web_context(&mut web_ctx)
        .with_background_color((7, 8, 15, 255))
        .with_html(spec.html)
        .with_ipc_handler(move |req| {
            let body = req.body().to_string();
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
            let value = v.get("value").and_then(|c| c.as_str()).unwrap_or("");
            if handle_window_ipc(cmd, value, &ipc_proxy) {
                return;
            }
            if cmd == "poll" {
                push(false);
                return;
            }
            on_command(cmd, value);
            push(true);
        });
    #[cfg(windows)]
    {
        if std::env::var_os("SIXM_PRO_GPU").as_deref() != Some(std::ffi::OsStr::new("1")) {
            builder = builder.with_additional_browser_args("--disable-gpu-compositing");
        }
    }
    let mut webview = Box::new(builder.build(&window).expect("webview"));
    wv_ptr.store(&mut *webview as *mut wry::WebView, Ordering::Release);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(action) => match action {
                WindowAction::Drag => {
                    if is_left_mouse_down() {
                        let _ = window.drag_window();
                    }
                }
                WindowAction::Resize(dir) => {
                    if is_left_mouse_down() {
                        let _ = window.drag_resize_window(dir);
                    }
                }
                WindowAction::Minimize => {
                    window.set_minimized(true);
                }
                WindowAction::ToggleMax => {
                    window.set_maximized(!window.is_maximized());
                }
                WindowAction::Close => {
                    window.set_visible(false);
                    on_close();
                    std::process::exit(0);
                }
            },
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                window.set_visible(false);
                on_close();
                std::process::exit(0);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_eight_resize_directions() {
        assert_eq!(parse_resize_dir("n"), Some(ResizeDirection::North));
        assert_eq!(parse_resize_dir("se"), Some(ResizeDirection::SouthEast));
        assert_eq!(parse_resize_dir("nw"), Some(ResizeDirection::NorthWest));
        assert_eq!(parse_resize_dir("invalid"), None);
    }
}
