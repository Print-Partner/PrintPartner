//! The Connected app's window and tray (GRE-1676).
//!
//! Nothing here starts a core, resolves a data directory or reads the staged
//! runtime. The window shows the remembered install, or the address form when
//! there is none or it does not answer. `pp_desktop::connected` holds the
//! rules; this module binds them to Tauri. With no data directory there is no
//! `core.log`, so failures go to stderr as fixed codes.

use anyhow::{Context, Result};
use pp_desktop::connected::{
    Entry, Gate, InstallAddress, Problem, Remembered, TRAY, Verdict, form_path, form_url,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tauri::{
    AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent,
    menu::{IsMenuItem, Menu, MenuItem},
    tray::TrayIconBuilder,
    webview::{DownloadEvent, NewWindowResponse, PageLoadEvent},
};

const WINDOW: &str = "main";
const LABELS: [&str; TRAY.len()] = [
    "Show Print Partner",
    "Change address…",
    "Use this computer's own install",
    "Quit Print Partner",
];

struct Shell {
    gate: Gate,
    store: Remembered,
}

impl Shell {
    /// Checks what the address form sent and returns the page to show next:
    /// the install once it answers and its address is saved, otherwise the
    /// form again with the reason.
    async fn connect(&self, input: &str) -> Result<Url> {
        let problem = match Entry::parse(input) {
            None => Problem::Invalid,
            Some(entry) if !entry.address.reachable().await => Problem::Unreachable,
            Some(entry) => match self.store.save(Some(&entry.address)) {
                Ok(()) => {
                    self.gate.connect(&entry);
                    return Ok(entry.first);
                }
                Err(error) => {
                    eprintln!("connected_address_not_saved: {error:#}");
                    Problem::NotRemembered
                }
            },
        };
        form_url(Some(problem), Some(input))
    }

    fn title(&self) -> String {
        match self.gate.install() {
            Some(install) => format!("Print Partner — {}", install.as_str()),
            None => "Print Partner".to_owned(),
        }
    }
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn navigate(app: &AppHandle, shell: &Shell, target: Result<Url>) {
    let Some(window) = app.get_webview_window(WINDOW) else {
        return;
    };
    let _ = window.set_title(&shell.title());
    match target {
        Ok(url) => {
            if window.navigate(url).is_err() {
                eprintln!("connected_navigation_failed");
            }
        }
        Err(_) => eprintln!("connected_form_unavailable"),
    }
}

/// Runs the app as a Connected app until Quit. `ask` opens the address form
/// first. Returns the exit code and whether to start the app again on this
/// computer's own install.
pub(crate) fn run(
    runtime: &tokio::runtime::Runtime,
    app: tauri::App,
    store: Remembered,
    address: Option<InstallAddress>,
    ask: bool,
    visible: bool,
    test_exit: Option<u64>,
) -> Result<(u8, bool)> {
    // `--connect` asks for the address form even when an address is remembered.
    let reachable = !ask
        && address
            .as_ref()
            .is_some_and(|address| runtime.block_on(address.reachable()));
    let start = match &address {
        Some(address) if reachable => WebviewUrl::External(address.url()),
        Some(address) => WebviewUrl::App(
            form_path(
                (!ask).then_some(Problem::Unreachable),
                Some(&address.as_str()),
            )
            .into(),
        ),
        None => WebviewUrl::App(form_path(None, None).into()),
    };
    println!(
        "{}",
        serde_json::json!({"connected_app": {
            "remembered": address.is_some(),
            "shows": if reachable { "install" } else { "address_form" },
        }})
    );
    let shell = Arc::new(Shell {
        gate: Gate::new(address.filter(|_| reachable)),
        store,
    });
    let downloads = {
        let shell = shell.clone();
        pp_desktop::downloads::DownloadPolicy::admitting(
            move |url| {
                shell
                    .gate
                    .install()
                    .is_some_and(|install| install.admits(url))
            },
            app.path().download_dir().ok(),
        )
    };
    let (gate_shell, gate_app) = (shell.clone(), app.handle().clone());
    let window = WebviewWindowBuilder::new(&app, WINDOW, start)
        .title(shell.title())
        .visible(visible)
        .inner_size(1280.0, 850.0)
        .min_inner_size(900.0, 650.0)
        .on_navigation(move |url| match gate_shell.gate.decide(url) {
            Verdict::Allow => true,
            Verdict::Deny => false,
            Verdict::Submit(input) => {
                let (app, shell) = (gate_app.clone(), gate_shell.clone());
                tauri::async_runtime::spawn(async move {
                    let target = shell.connect(&input).await;
                    navigate(&app, &shell, target);
                });
                false
            }
        })
        .on_page_load({
            let shell = shell.clone();
            move |window, payload| {
                if matches!(payload.event(), PageLoadEvent::Finished)
                    && let Some(first) = shell.gate.finish_sign_in(payload.url())
                {
                    let _ = window.navigate(first);
                }
            }
        })
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(move |webview, event| match event {
            DownloadEvent::Requested { url, destination } => {
                match downloads.place(webview.label(), &url, destination) {
                    Ok(path) => {
                        *destination = path;
                        true
                    }
                    Err(denied) => {
                        eprintln!("{}", denied.code());
                        false
                    }
                }
            }
            DownloadEvent::Finished { .. } => true,
            _ => false,
        })
        .build()
        .context("Native window initialization failed")?;
    let hide = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = hide.hide();
        }
    });
    let relaunch = Arc::new(AtomicBool::new(false));
    build_tray(&app, shell, relaunch.clone()).context("Native tray initialization failed")?;
    let app_handle = app.handle().clone();
    let stop_signal = runtime.spawn(async move {
        let timed = async {
            match test_exit {
                Some(seconds) => tokio::time::sleep(std::time::Duration::from_secs(seconds)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = pp_desktop::platform::terminate() => {},
            _ = timed => {},
        }
        app_handle.exit(0);
    });
    let exit_code = app.run_return(move |app, event| {
        if pp_desktop::platform::reopen_requested(&event) {
            show_window(app);
        }
    });
    stop_signal.abort();
    Ok((
        u8::try_from(exit_code).unwrap_or(1),
        relaunch.load(Ordering::Acquire),
    ))
}

fn build_tray(app: &tauri::App, shell: Arc<Shell>, relaunch: Arc<AtomicBool>) -> Result<()> {
    let items = TRAY
        .iter()
        .zip(LABELS)
        .map(|(id, label)| MenuItem::with_id(app, *id, label, true, None::<&str>))
        .collect::<tauri::Result<Vec<_>>>()?;
    let listed: Vec<&dyn IsMenuItem<tauri::Wry>> = items
        .iter()
        .map(|item| item as &dyn IsMenuItem<tauri::Wry>)
        .collect();
    let menu = Menu::with_items(app, &listed)?;
    let icon = app
        .default_window_icon()
        .context("Desktop icon missing")?
        .clone();
    TrayIconBuilder::with_id("printpartner")
        .icon(icon)
        .tooltip("Print Partner")
        .menu(&menu)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show" => show_window(app),
            "change" => {
                // Unpin first, so the form may load; the remembered address
                // stays on disk until another one connects.
                if let Some(install) = shell.gate.install() {
                    shell.gate.ask();
                    navigate(app, &shell, form_url(None, Some(&install.as_str())));
                }
                show_window(app);
            }
            "disconnect" => match shell.store.forget() {
                Ok(()) => {
                    relaunch.store(true, Ordering::Release);
                    app.exit(0);
                }
                Err(error) => eprintln!("connected_address_not_forgotten: {error:#}"),
            },
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}
