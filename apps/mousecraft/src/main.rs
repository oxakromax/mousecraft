//! mousecraft settings app (GPUI). See docs/ARCHITECTURE.md, "Settings app".

// A release build is a windowed program: no console on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui::{AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::{Root, Theme, ThemeMode};

mod assets;
mod backend;
mod language;
mod model;
mod service;
mod strings;
mod ui;

const USAGE: &str = "usage: mousecraft [--demo] [--theme light|dark] [--show VIEW]
       mousecraft --start-daemon
       mousecraft --version

  --demo          sample data, no daemon and no config file
  --theme         force a theme instead of following the system
  --show          open on PROFILE:LAYER, or on a panel: add, add-button, macro, record
  --start-daemon  start mousecraftd and exit, without a window";

#[derive(Debug, Default)]
pub struct Options {
    pub demo: bool,
    pub theme: Option<ThemeMode>,
    pub show: Option<String>,
    pub start_daemon: bool,
    pub version: bool,
    /// The language picked in the window; `None` follows the system.
    pub language: Option<strings::Lang>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--demo" => options.demo = true,
            "--start-daemon" => options.start_daemon = true,
            "--version" | "-V" => options.version = true,
            "--theme" => {
                options.theme = Some(match args.next().as_deref() {
                    Some("light") => ThemeMode::Light,
                    Some("dark") => ThemeMode::Dark,
                    _ => return Err(USAGE.into()),
                })
            }
            "--show" => options.show = Some(args.next().ok_or(USAGE)?),
            _ => return Err(USAGE.into()),
        }
    }
    Ok(options)
}

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let mut options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(usage) => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    };
    if options.version {
        println!("mousecraft {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if !options.demo {
        options.language = language::load(&language::path());
    }
    let lang = options.language.unwrap_or_else(strings::Lang::from_env);
    if options.start_daemon {
        return service::start().map_err(|e| anyhow::anyhow!(lang.start_error(&e)));
    }

    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx| {
            gpui_component::init(cx);
            // The texts of the component library itself, such as "Search...".
            gpui_component::set_locale(lang.code());
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1180.), px(760.)),
                    cx,
                ))),
                window_min_size: Some(size(px(900.), px(560.))),
                titlebar: Some(TitlebarOptions {
                    title: Some(lang.window_title().into()),
                    ..Default::default()
                }),
                app_id: Some("io.github.oxakromax.mousecraft".into()),
                icon: assets::window_icon(cx),
                ..Default::default()
            };
            let opened = cx.open_window(window_options, move |window, cx| {
                match options.theme {
                    Some(mode) => Theme::change(mode, Some(window), cx),
                    None => {
                        Theme::sync_system_appearance(Some(window), cx);
                        window
                            .observe_window_appearance(|window, cx| {
                                Theme::sync_system_appearance(Some(window), cx);
                            })
                            .detach();
                    }
                }
                window.set_window_title(lang.window_title());
                let view = cx.new(|cx| ui::SettingsView::new(&options, lang, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            });
            cx.spawn(async move |cx| {
                if let Err(error) = opened.await {
                    log::error!("cannot open the window: {error:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options, String> {
        parse_args(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn arguments() {
        assert!(!parse(&[]).unwrap().demo);
        let options = parse(&["--demo", "--theme", "dark"]).unwrap();
        assert!(options.demo);
        assert_eq!(options.theme, Some(ThemeMode::Dark));
        assert!(parse(&["--version"]).unwrap().version);
        assert!(parse(&["--theme"]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }
}
