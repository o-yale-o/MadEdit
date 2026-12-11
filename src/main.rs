// Windows 發行版不顯示主控台視窗
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod core;
#[cfg(target_os = "macos")]
mod macos;
mod single_instance;
#[cfg(test)]
mod test_support;

mod graphics;
mod probe;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

fn main() -> eframe::Result {
    // First entry of the diagnostics flight recorder: proves the app reached main
    // (if the window disappears even earlier, the log makes that distinguishable).
    // The append-only log is rotated here so it cannot grow without bound.
    probe::rotate_at_start(2 * 1024 * 1024);
    probe::record(format!("START v{}", env!("CARGO_PKG_VERSION")));
    // Crash black box: a Rust panic unwinds to exit code 101 without any WER or event
    // log entry — the window just vanishes with nothing to investigate afterwards.
    // Route the panic message, thread and backtrace into madedit-probe.log in the
    // settings directory while keeping the default stderr output; writing is
    // best-effort so the hook itself cannot fail twice.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        probe::record(format!(
            "PANIC thread={:?} id={:?}: {info}\n{}",
            std::thread::current().name(),
            std::thread::current().id(),
            std::backtrace::Backtrace::force_capture()
        ));
        default_hook(info);
    }));
    #[cfg(target_os = "macos")]
    macos::install();
    // 命令列：MadEdit [檔案...] [--screenshot <輸出.png>]（截圖供自動化測試使用）
    let mut files = Vec::new();
    let mut screenshot = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--screenshot" {
            screenshot = args.next().map(PathBuf::from);
        } else {
            files.push(PathBuf::from(a));
        }
    }

    // 截圖測試獨立執行，避免把測試檔案送進使用者正在編輯的視窗。
    let instance = if screenshot.is_none() {
        let directory = core::settings::Settings::path()
            .and_then(|p| p.parent().map(PathBuf::from))
            .ok_or_else(|| {
                eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    "找不到 MadEdit 設定目錄",
                )))
            })?;
        match single_instance::Instance::start(&directory, files.clone())
            .map_err(|e| eframe::Error::AppCreation(Box::new(e)))?
        {
            Some(instance) => Some(instance),
            None => return Ok(()),
        }
    } else {
        None
    };

    let settings = core::settings::Settings::load();
    let size = settings.window_size.unwrap_or((1200.0, 780.0));
    let backend = settings.graphics_backend;
    let gpu_pref = settings.gpu_preference;
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("MadEdit")
        .with_inner_size([size.0.max(400.0), size.1.max(300.0)])
        .with_min_inner_size([400.0, 300.0])
        .with_drag_and_drop(true);
    // Windows：去掉系統標題欄，由 egui 繪製（圖示 + 選單列 + 視窗按鈕），
    // 縮放邊框與拖動由 window_subclass（src/app/titlebar.rs）以 WM_NCHITTEST 補回。
    #[cfg(windows)]
    {
        viewport = viewport.with_decorations(false);
    }
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../assets/madedit-icon.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    // egui 預設向顯示卡要求固定的資源上限（OpenGL 後端用 WebGL2 標準值），
    // 舊版 Mesa 軟體繪製（如 Ubuntu 20.04 的 llvmpipe）達不到時會直接啟動失敗。
    // 這裡把要求值壓到顯示卡實際支援的範圍內；編輯器只畫 2D 介面，用不到那麼多。
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = graphics::backends_for(backend);
        setup.power_preference = graphics::power_preference_for(gpu_pref);
        let base = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut desc = base(adapter);
            desc.required_limits = desc.required_limits.or_worse_values_from(&adapter.limits());
            desc
        });
    }
    // Diagnostics: which backend and GPU preference the settings asked for and whether
    // wgpu's own environment variables override them (then a startup failure cannot be
    // blamed on the settings).
    probe::record(format!(
        "BACKEND setting={} gpu_preference={} env_backend_override={:?} env_power_pref_override={:?}",
        backend.display_name(),
        gpu_pref.display_name(),
        eframe::egui_wgpu::wgpu::Backends::from_env(),
        eframe::egui_wgpu::wgpu::PowerPreference::from_env()
    ));
    let result = eframe::run_native(
        "MadEdit",
        options,
        Box::new(|cc| {
            let mut app = app::App::new(cc, files, screenshot);
            if let Some(instance) = instance {
                instance.attach_context(&cc.egui_ctx);
                app.instance = Some(instance);
            }
            Ok(Box::new(app))
        }),
    );
    // With this project's configuration `run_and_return` defaults to true, so an eframe
    // error (e.g. graphics-layer init/presentation failure) surfaces here as an Err
    // return (exit code 1) rather than an internal exit(0); record it so the exit path
    // is identifiable afterwards.
    if let Err(err) = &result {
        probe::record(format!("NATIVE_EXIT error={err:?}"));
        // A non-default backend that cannot start must not brick the program: restore the
        // default and tell the user on the next start. `WGPU_BACKEND` overriding the
        // setting (or the default itself failing) is not blamed on the setting.
        if matches!(err, eframe::Error::Wgpu(_))
            && eframe::egui_wgpu::wgpu::Backends::from_env().is_none()
            && backend != core::settings::GraphicsBackend::DirectX
        {
            if let Some(dir) = core::settings::Settings::path()
                .and_then(|p| p.parent().map(std::path::PathBuf::from))
            {
                graphics::write_startup_notice(&dir, backend);
            }
            // Reload instead of reusing the startup snapshot: `on_exit` has already saved
            // this session's windows, history and geometry, and saving the snapshot would
            // roll them back. Only the backend field is rewritten.
            let mut fixed = core::settings::Settings::load();
            fixed.graphics_backend = core::settings::GraphicsBackend::DirectX;
            let _ = fixed.save();
            probe::record(format!(
                "BACKEND_FALLBACK from={} to=DirectX 12",
                backend.display_name()
            ));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    /// 內嵌的視窗圖示（原版調色盤格式 PNG）必須能被 eframe 解碼
    #[test]
    fn test_window_icon_decodes() {
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/madedit-icon.png"))
            .unwrap();
        assert_eq!((icon.width, icon.height), (48, 48));
    }
}
