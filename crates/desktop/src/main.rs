use std::{path::Path, process::ExitCode};
const APP_NAME: &str = "Muteki";
#[allow(dead_code)]
pub use muteki_server::shell_env;
#[cfg(target_os = "macos")]
mod attachments;
#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod storage;
#[cfg(target_os = "macos")]
mod bridge;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
mod scheme;
#[cfg(target_os = "macos")]
mod speech;
#[cfg(target_os = "macos")]
mod connections;
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(target_os = "macos")]
mod policy;
#[cfg(target_os = "macos")]
mod update_files;
#[cfg(target_os = "macos")]
mod update_runner;
#[cfg(target_os = "macos")]
mod updates;

#[cfg(target_os = "macos")]
use nsh_core::prelude::*;

#[cfg(target_os = "macos")]
#[component]
fn MutekiApp() -> impl IntoElement {
    nsh_core::element::desktop::set_title_bar(nsh_core::desktop::TitleBarStyle::Hidden, Some(px(44.0)));
    let context = bridge::context();
    native::register_main_window(&context.origin);
    let main_ref = element_ref();
    let shell = bridge::Shell::new(main_ref);
    let script = include_str!("bridge.js")
        .replace("/*__MUTEKI_BROWSER_PAGE__*/", include_str!("browser_page.js"))
        .replace("__MUTEKI_BRIDGE_KEY__", &context.key)
        .replace("__MUTEKI_WINDOW_ID__", "main");
    let main = {
        let (receive, loading, loaded) = (shell.clone(), shell.clone(), shell.clone());
        web_view(format!("{}/chat", context.origin.trim_end_matches('/')))
            .injected_java_script_before_content(script)
            .element_ref(&main_ref)
            .test_id(native::MAIN_ID)
            .on_message(move |data: &str| receive.receive(data))
            .on_load_start(move |_: &WebNavigation| loading.main_loading())
            .on_load(move |_: &WebNavigation| loaded.main_loaded())
            .size_full()
    };
    view().size_full().child(main)
}

const HELP: &str = "Muteki NSH desktop

Usage: muteki-desktop [--client] [--connect=URI]

Starts the embedded Rust engine (unless --client) and static web frontend via muteki-app://workbench.
--client: pure client mode without starting a local engine.
--connect=URI: implies --client and connects the main window to URI on startup.
MUTEKI_STATE_DIR overrides persistent storage.
MUTEKI_UI_ORIGIN overrides the frontend origin (default muteki-app://workbench).
MUTEKI_UPDATE_TEST_FEED=http://127.0.0.1:PORT replaces GitHub Releases with a local test feed.
Development requires a built apps/frontend/dist (or a running Vite dev server).
The packaged application embeds the built static frontend directly inside Contents/Resources/frontend.

Storage preparation (without opening a window):\n  --muteki-prepare-storage\n\nUpdate modes (started by the app itself):
  --muteki-channel=candidate --muteki-environment-root=DIR --muteki-self-check
  --muteki-environment-root=DIR --muteki-update-journal=FILE
  --muteki-update-runner=FILE [--recover]";

#[derive(Default)]
struct Options {
    candidate: bool,
    prepare_storage: bool,
    client: bool,
    connect: Option<String>,
    root: Option<std::path::PathBuf>,
    self_check: bool,
    journal: Option<std::path::PathBuf>,
    runner: Option<std::path::PathBuf>,
    recover: bool,
    deep_links: Vec<String>,
}

fn parse() -> Result<Option<Options>, String> {
    let mut options = Options::default();
    for arg in std::env::args().skip(1) {
        let value = |prefix: &str| arg.strip_prefix(prefix).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
        match arg.as_str() {
            "--help" | "-h" => return Ok(None),
            "--client" => options.client = true,
            "--muteki-channel=candidate" => options.candidate = true,
            "--muteki-self-check" => options.self_check = true,
            "--recover" => options.recover = true,
            "--muteki-prepare-storage" => options.prepare_storage = true,
            _ if arg.starts_with("--connect=") => {
                let uri = arg.strip_prefix("--connect=").unwrap_or("").trim();
                if uri.is_empty() {
                    return Err("--connect requires a channel URI.".into());
                }
                options.client = true;
                options.connect = Some(uri.to_owned());
            }
            _ if arg.starts_with("--muteki-environment-root=") => options.root = value("--muteki-environment-root="),
            _ if arg.starts_with("--muteki-update-journal=") => options.journal = value("--muteki-update-journal="),
            _ if arg.starts_with("--muteki-update-runner=") => options.runner = value("--muteki-update-runner="),
            _ if arg.starts_with("muteki://") => options.deep_links.push(arg),
            _ => return Err(format!("Unknown argument: {arg}. Use --help.")),
        }
    }
    let absolute = |path: &Option<std::path::PathBuf>| path.as_ref().is_none_or(|p| p.is_absolute());
    if !absolute(&options.root) || !absolute(&options.journal) || !absolute(&options.runner) {
        return Err("Update paths must be absolute.".into());
    }
    if options.client && (options.self_check || options.journal.is_some() || options.runner.is_some() || options.prepare_storage) {
        return Err("--client and --connect cannot be combined with update or storage preparation flags.".into());
    }
    if options.self_check && !(options.candidate && options.root.is_some()) {
        return Err("Candidate self-check requires an isolated candidate environment.".into());
    }
    if options.journal.is_some() && (options.root.is_none() || options.candidate || options.self_check) {
        return Err("An update journal needs the environment root and the stable channel.".into());
    }
    if options.recover && options.runner.is_none() {
        return Err("--recover belongs to the update runner.".into());
    }
    Ok(Some(options))
}

fn main() -> ExitCode {
    match muteki_server::runtime_guardian::entry() {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => {}
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    }
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("src-native-hook" | "runner")
    ) {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(error) => {
                eprintln!("Cannot initialize runtime: {error}");
                return ExitCode::FAILURE;
            }
        };
        let res = rt.block_on(async {
            if muteki_server::src_native_hook::entry().await? {
                return Ok(());
            }
            if std::env::args().nth(1).as_deref() == Some("runner") {
                return muteki_server::runner::entry().await;
            }
            Ok(())
        });
        return match res {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    match parse() {
        Ok(Some(options)) => run(options),
        Ok(None) => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn fail_journal(file: &Path, error: &str) {
    if let Err(write) = update_runner::patch(file, serde_json::json!({"phase": "failed", "error": error})) {
        eprintln!("Cannot record the failed update: {write}");
    }
}

/// GUI apps on macOS often inherit a 256 soft (and sometimes hard) NOFILE
/// limit; native engines need more descriptors to spawn. Raise hard first when
/// needed, then soft, without exceeding the requested floor.
#[cfg(unix)]
fn raise_nofile_soft_limit(min_soft: u64) {
    unsafe {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            return;
        }
        let want = min_soft as libc::rlim_t;
        if lim.rlim_max != libc::RLIM_INFINITY && lim.rlim_max < want {
            lim.rlim_max = want;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) != 0 {
                let _ = libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim);
            }
        }
        let ceiling = if lim.rlim_max == libc::RLIM_INFINITY {
            want
        } else {
            want.min(lim.rlim_max)
        };
        if lim.rlim_cur >= ceiling {
            return;
        }
        lim.rlim_cur = ceiling;
        let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &lim);
    }
}

#[cfg(target_os = "macos")]
fn run(options: Options) -> ExitCode {
    use nsh_platform_macos as platform;
    #[cfg(unix)]
    raise_nofile_soft_limit(65_536);
    if let Some(file) = &options.runner {
        return match update_runner::run_helper(file, options.recover) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Update helper failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if options.prepare_storage {
        let result = storage::installed_root().and_then(|root| {
            storage::prepare_legacy(&root)?;
            println!("{}", root.display());
            Ok(())
        });
        return match result { Ok(()) => ExitCode::SUCCESS, Err(error) => { eprintln!("Storage preparation failed: {error}"); ExitCode::FAILURE } };
    }
    if platform::objc2::MainThreadMarker::new().is_none() {
        eprintln!("Muteki must start on the main thread.");
        return ExitCode::FAILURE;
    }
    if let Some(root) = &options.root {
        // SAFETY: still single-threaded; nothing else reads the environment yet.
        unsafe { std::env::set_var("MUTEKI_STATE_DIR", root) };
    }
    if options.self_check {
        backend::isolate(false);
    }
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            eprintln!("Cannot locate Muteki: {error}");
            return ExitCode::FAILURE;
        }
    };
    let bundled = executable
        .parent()
        .and_then(Path::parent)
        .is_some_and(|directory| directory.file_name().is_some_and(|name| name == "Contents"));
    let root = match backend::state_directory(&executable, bundled) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("Cannot start Muteki: {error}");
            return ExitCode::FAILURE;
        }
    };
    let installed = bundled && !backend::workspace_package(&executable);
    let _storage_lock = if installed && !options.client {
        match std::fs::create_dir_all(&root).map_err(|error| error.to_string()).and_then(|()| storage::lock(&root.join("desktop.lock"))) {
            Ok(lock) => Some(lock),
            Err(error) => { eprintln!("Cannot open Muteki data: {error}"); if !options.self_check { native::alert(true, "无法打开 Muteki 数据", &error, &["好"]); } return ExitCode::FAILURE; }
        }
    } else { None };
    if let Some(file) = &options.journal {
        let journal = update_files::read_json(file).ok();
        let valid = file.parent().and_then(Path::parent) == Some(root.join("updates").as_path())
            && journal.as_ref().is_some_and(|j| j["environmentRoot"].as_str() == Some(&*root.to_string_lossy()) && j["phase"] == "validating");
        if !valid {
            eprintln!("Update recovery context does not match this environment.");
            return ExitCode::FAILURE;
        }
        backend::isolate(true);
    }
    let channel = if options.candidate {
        "candidate"
    } else if !bundled || backend::workspace_package(&executable) {
        "development"
    } else {
        "stable"
    };
    updates::configure(updates::Setup { bundle: bundled.then(|| update_files::bundle_of(&executable)).flatten(), channel, root: root.clone() });
    if channel == "stable" && options.journal.is_none() && !options.client {
        match update_runner::recover_at_launch(&root) {
            Ok(false) => {}
            Ok(true) => return ExitCode::SUCCESS,
            Err(error) => {
                backend::record_startup_error(&executable, bundled, &error);
                eprintln!("Cannot start Muteki: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    let services = match backend::start(&executable, bundled, options.client) {
        Ok(services) => services,
        Err(error) => {
            backend::record_startup_error(&executable, bundled, &error);
            eprintln!("Cannot start Muteki: {error}");
            if let Some(file) = &options.journal {
                fail_journal(file, &error);
            }
            if options.self_check {
                let _ = update_files::atomic_json(&root.join("candidate-result.json"), &serde_json::json!({"status": "failed", "error": error}));
            }
            if bundled && !options.self_check { native::alert(true, "Muteki 启动失败", &error, &["好"]); }
            return ExitCode::FAILURE;
        }
    };
    if options.self_check {
        let result = update_runner::self_check();
        drop(services);
        let record = result.clone().unwrap_or_else(|error| serde_json::json!({"status": "failed", "error": error}));
        if let Err(error) = update_files::atomic_json(&root.join("candidate-result.json"), &record) {
            eprintln!("Cannot record the candidate check: {error}");
            return ExitCode::FAILURE;
        }
        return if result.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    if let Some(file) = &options.journal {
        if let Err(error) = update_runner::admit(file) {
            backend::record_startup_error(&executable, bundled, &error);
            fail_journal(file, &error);
            return ExitCode::FAILURE;
        }
        updates::complete_when_ready(file.clone());
    }
    let _services = services;
    for link in options.deep_links {
        bridge::queue_startup_deep_link(link);
    }
    let context = backend::ui_origin().map(|origin| bridge::Context {
        origin,
        state: root.clone(),
        key: uuid::Uuid::new_v4().simple().to_string(),
        local_available: !options.client,
        initial_connect: options.connect.clone(),
    });
    match context {
        Ok(context) => {if let Err(error)=bridge::set_context(context){backend::record_startup_error(&executable,bundled,&error.message);eprintln!("Cannot initialize desktop connection: {}",error.message);return ExitCode::FAILURE;}},
        Err(error) => {
            backend::record_startup_error(&executable, bundled, &error);
            eprintln!("Cannot start Muteki: {error}");
            return ExitCode::FAILURE;
        }
    }
    platform::set_webview_configurator(native::configure_main_webview);
    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<MutekiApp>().app_id(update_files::BUNDLE_ID)),
        platform::AppOptions {
            title: APP_NAME.into(),
            app_id: update_files::BUNDLE_ID.into(),
            size: (1280, 860),
            ..Default::default()
        },
    )
}

#[cfg(not(target_os = "macos"))]
fn run(_: Options) -> ExitCode {
    eprintln!("Muteki desktop requires macOS. Use node scripts/dev.mjs --web for the web UI.");
    ExitCode::FAILURE
}
