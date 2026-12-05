use anyhow::Context;
use clap::Parser;
use muteki_server::{
    channel_server::{RemoteChannelConfig, RemoteChannelContext},
    engine::{EngineConfig, HeadlessEngine, run_import},
    web,
};
use std::{
    future::IntoFuture,
    net::IpAddr,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(version, about = "Muteki local service")]
struct Options {
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,
    /// Address the web UI listens on; a non-loopback UI also requires a password.
    #[arg(long)]
    ui_host: Option<IpAddr>,
    #[arg(long)]
    port: Option<u16>,
    #[arg(long)]
    ui_port: Option<u16>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    web_dir: Option<PathBuf>,
    #[arg(long)]
    import_from: Option<PathBuf>,
    #[arg(long, requires = "import_from")]
    import_only: bool,
    /// Dedicated TLS-only endpoint for outbound remote Runner connections.
    #[arg(long, requires_all = ["runner_tls_cert", "runner_tls_key"])]
    runner_tls_listen: Option<std::net::SocketAddr>,
    #[arg(long, requires = "runner_tls_listen")]
    runner_tls_cert: Option<PathBuf>,
    #[arg(long, requires = "runner_tls_listen")]
    runner_tls_key: Option<PathBuf>,
    #[arg(long)]
    channel_listen: Option<String>,
    #[arg(long)]
    channel_transport: Option<String>,
    #[arg(long)]
    channel_unix: Option<PathBuf>,
    #[arg(long)]
    channel_cert: Option<PathBuf>,
    #[arg(long)]
    channel_key: Option<PathBuf>,
    #[arg(long)]
    channel_public_host: Option<String>,
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn default_web_state_dir() -> PathBuf {
    let exe_release = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().and_then(Path::parent).map(Path::to_path_buf));
    let install_root = non_empty_env("MUTEKI_INSTALL_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            exe_release.as_deref().map(|release| {
                release
                    .parent()
                    .and_then(Path::parent)
                    .unwrap_or(release)
                    .to_path_buf()
            })
        })
        .unwrap_or_else(|| PathBuf::from("."));
    if let Ok(raw) = std::fs::read(install_root.join("install.json"))
        && let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&raw)
        && let Some(native_state) = meta["native_state_root"].as_str().filter(|s| !s.is_empty())
    {
        return PathBuf::from(native_state);
    }
    install_root.join("data/state")
}

fn discover_web_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(base) = exe.parent().and_then(Path::parent)
    {
        candidates.push(base.join("frontend"));
        candidates.push(base.join("Resources/frontend"));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/frontend/dist"));
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

/// GUI-spawned servers often inherit a 256 soft (and sometimes hard) NOFILE
/// limit; raising both keeps native engine spawns from failing with EMFILE.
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    #[cfg(unix)]
    raise_nofile_soft_limit(65_536);
    if muteki_server::runtime_guardian::entry()? { return Ok(()); }
    if muteki_server::src_native_hook::entry().await? { return Ok(()); }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "muteki_server=info".into()),
        )
        .init();
    if std::env::args().nth(1).as_deref() == Some("runner") { return muteki_server::runner::entry().await; }
    if let Some(code)=muteki_server::system_api::management_cli_entry().await{std::process::exit(code);}
    let first_arg = std::env::args().nth(1);
    let web_mode = first_arg.as_deref() == Some("web");
    let headless_mode = first_arg.as_deref() == Some("headless");
    let options = if web_mode || headless_mode {
        Options::parse_from(std::env::args().take(1).chain(std::env::args().skip(2)))
    } else {
        Options::parse()
    };
    let channel_listen = options
        .channel_listen
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_LISTEN"));
    let channel_transport = options
        .channel_transport
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_TRANSPORT"));
    let channel_unix = options
        .channel_unix
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_UNIX").map(PathBuf::from));
    let channel_cert = options
        .channel_cert
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_CERT").map(PathBuf::from));
    let channel_key = options
        .channel_key
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_KEY").map(PathBuf::from));
    let channel_public_host = options
        .channel_public_host
        .or_else(|| non_empty_env("MUTEKI_CHANNEL_PUBLIC_HOST"));
    if channel_cert.is_some() != channel_key.is_some() {
        anyhow::bail!("MUTEKI_CHANNEL_CERT and MUTEKI_CHANNEL_KEY must be set together.");
    }
    let state_dir: PathBuf = options
        .state_dir
        .or_else(|| non_empty_env("MUTEKI_STATE_DIR").map(PathBuf::from))
        .unwrap_or_else(|| {
            if web_mode {
                default_web_state_dir()
            } else {
                PathBuf::from(".state")
            }
        });
    if options.import_only {
        if let Some(source) = options.import_from.as_deref() {
            let summary = run_import(&state_dir, source)?;
            println!("{summary}");
        }
        return Ok(());
    }

    let managed_desktop = non_empty_env("MUTEKI_MANAGED_DESKTOP").as_deref() == Some("1");
    let desktop_control_token = non_empty_env("MUTEKI_DESKTOP_CONTROL_TOKEN");
    let maintenance = non_empty_env("MUTEKI_DESKTOP_MAINTENANCE").as_deref() == Some("1");

    if headless_mode {
        let engine_config = EngineConfig {
            state_dir,
            managed_desktop,
            desktop_control_token: desktop_control_token.clone(),
            maintenance,
            import_from: options.import_from,
            import_only: false,
            exposed_listener: false,
            api_port_override: None,
            ui_port_override: None,
            runner_tls_listen: options.runner_tls_listen,
            runner_tls_cert: options.runner_tls_cert,
            runner_tls_key: options.runner_tls_key,
            web_dir: None,
            ui_https: false,
            channel_listen: channel_listen.clone(),
            channel_transport: channel_transport.clone(),
            channel_unix: channel_unix.clone(),
            channel_cert: channel_cert.clone(),
            channel_key: channel_key.clone(),
            channel_public_host: channel_public_host.clone(),
            exposure_bind_label: channel_listen.clone(),
            disable_local_runner: false,
        };
        let engine = HeadlessEngine::boot(engine_config).await?;
        if !engine.channel_manager().status().running && channel_unix.is_none() {
            let default_cfg = RemoteChannelConfig {
                enabled: true,
                listen: channel_listen.unwrap_or_else(|| "127.0.0.1:9443".to_owned()),
                transport: channel_transport.unwrap_or_else(|| "auto".to_owned()),
                public_host: channel_public_host,
            };
            let ctx = RemoteChannelContext {
                state_dir: engine.state_dir().to_path_buf(),
                state: engine.state().clone(),
                access: engine.access().clone(),
                router: engine.router().clone(),
                desktop_control_token,
                ui_port: None,
                ui_https: false,
                unix_path: channel_unix,
                cert_path: channel_cert,
                key_path: channel_key,
            };
            engine
                .channel_manager()
                .apply(&ctx, &default_cfg)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        let status = engine.channel_manager().status();
        if let Some(mcp_port) = engine.mcp_port() {
            tracing::info!(mcp_port, "Muteki internal loopback MCP gateway bound");
        }
        if let Some(uris) = &status.uris {
            if let Some(uri) = &uris.quic {
                println!("Muteki channel (QUIC): {uri}");
            }
            if let Some(uri) = &uris.tls {
                println!("Muteki channel (TLS): {uri}");
            }
            if let Some(uri) = &uris.tcp {
                println!("Muteki channel (TCP): {uri}");
            }
            if let Some(uri) = &uris.unix {
                println!("Muteki channel (Unix): {uri}");
            }
        }
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .context("Register SIGTERM handler")?;
        #[cfg(unix)]
        let term_signal = sigterm.recv();
        #[cfg(not(unix))]
        let term_signal = std::future::pending::<Option<()>>();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term_signal => {},
        }
        engine.shutdown().await;
        return Ok(());
    }

    if !options.host.is_loopback() {
        anyhow::bail!("The HTTP API must bind loopback. Expose Web through the Web gateway instead.");
    }
    let ui_host: IpAddr = match options.ui_host {
        Some(host) => host,
        None => match non_empty_env("MUTEKI_UI_HOST") {
            Some(raw) => raw.parse().context("Invalid MUTEKI_UI_HOST")?,
            None => IpAddr::from([127, 0, 0, 1]),
        },
    };
    let api_port: u16 = match options.port {
        Some(port) => port,
        None => match non_empty_env("MUTEKI_API_PORT") {
            Some(raw) => raw.parse().context("Invalid MUTEKI_API_PORT")?,
            None => 8100,
        },
    };
    let requested_ui_port: Option<u16> = match options.ui_port {
        Some(port) => Some(port),
        None => match non_empty_env("MUTEKI_UI_PORT") {
            Some(raw) => Some(raw.parse().context("Invalid MUTEKI_UI_PORT")?),
            None if web_mode => Some(3101),
            None => None,
        },
    };
    let web_dir: Option<PathBuf> = options
        .web_dir
        .or_else(|| non_empty_env("MUTEKI_WEB_DIR").map(PathBuf::from))
        .or_else(|| if requested_ui_port.is_some() { discover_web_dir() } else { None });
    if requested_ui_port.is_some()
        && !web_dir
            .as_deref()
            .is_some_and(|dir| dir.join("index.html").is_file())
    {
        anyhow::bail!("Web frontend assets not found (missing index.html). Build apps/frontend first or pass --web-dir.");
    }
    let tls_cert = non_empty_env("MUTEKI_WEB_TLS_CERT").map(PathBuf::from);
    let tls_key = non_empty_env("MUTEKI_WEB_TLS_KEY").map(PathBuf::from);
    if tls_cert.is_some() != tls_key.is_some() {
        anyhow::bail!("MUTEKI_WEB_TLS_CERT and MUTEKI_WEB_TLS_KEY must be set together.");
    }
    let ui_https = tls_cert.is_some();
    let exposed = !options.host.is_loopback() || !ui_host.is_loopback();
    let bind = if options.host.is_loopback() { ui_host } else { options.host };

    let listener = tokio::net::TcpListener::bind((options.host, api_port))
        .await
        .context("Bind local service")?;
    let address = listener.local_addr()?;
    enum UiListener {
        Plain(tokio::net::TcpListener),
        Tls(muteki_server::runner_remote::transport::Listener),
    }
    let (ui_listener, bound_ui_port) = if let Some(port) = requested_ui_port {
        if port != 0 && port == address.port() {
            anyhow::bail!("UI port {port} cannot match API port {}", address.port());
        }
        let ui_addr = std::net::SocketAddr::new(ui_host, port);
        match (tls_cert.as_deref(), tls_key.as_deref()) {
            (Some(cert), Some(key)) => {
                let tls = muteki_server::runner_remote::transport::Listener::bind_with_limits(
                    ui_addr, cert, key, 128, 32,
                )
                .await
                .context("Bind TLS web UI listener")?;
                let port = axum::serve::Listener::local_addr(&tls)?.port();
                (Some(UiListener::Tls(tls)), Some(port))
            }
            _ => {
                let tcp = tokio::net::TcpListener::bind(ui_addr)
                    .await
                    .context("Bind web UI listener")?;
                let port = tcp.local_addr()?.port();
                (Some(UiListener::Plain(tcp)), Some(port))
            }
        }
    } else {
        (None, None)
    };

    let engine = HeadlessEngine::boot(EngineConfig {
        state_dir,
        managed_desktop,
        desktop_control_token,
        maintenance,
        import_from: options.import_from,
        import_only: false,
        exposed_listener: exposed,
        api_port_override: Some(address.port()),
        ui_port_override: bound_ui_port,
        runner_tls_listen: options.runner_tls_listen,
        runner_tls_cert: options.runner_tls_cert,
        runner_tls_key: options.runner_tls_key,
        web_dir,
        ui_https,
        channel_listen,
        channel_transport,
        channel_unix,
        channel_cert,
        channel_key,
        channel_public_host,
        exposure_bind_label: Some(bind.to_string()),
        disable_local_runner: false,
    })
    .await?;
    store_port(engine.state(), address.port())?;

    tracing::info!(%address,"Muteki Rust listener bound");
    if let Some(port) = bound_ui_port {
        let scheme = if ui_https { "https" } else { "http" };
        tracing::info!(%ui_host, ui_port = port, scheme, "Muteki Web listening");
        println!("Muteki Web starting at {scheme}://{ui_host}:{port} (API {address})");
    }
    let router = engine.router().clone();
    let api_router = router.clone().layer(axum::Extension(web::ListenerMeta {
        ui: false,
        https: false,
        loopback_ui: false,
    }));
    let ui_router = router.layer(axum::Extension(web::ListenerMeta {
        ui: true,
        https: ui_https,
        loopback_ui: ui_host.is_loopback(),
    }));
    let service = axum::serve(
        listener,
        api_router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .into_future();
    let ui_service = async move {
        match ui_listener {
            Some(UiListener::Plain(tcp)) => {
                axum::serve(
                    tcp,
                    ui_router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                )
                .await
            }
            Some(UiListener::Tls(tls)) => {
                let make_tls = tower::service_fn(
                    move |conn: axum::serve::IncomingStream<
                        '_,
                        muteki_server::runner_remote::transport::Listener,
                    >| {
                        let addr = *conn.remote_addr();
                        let router = ui_router
                            .clone()
                            .layer(axum::Extension(axum::extract::ConnectInfo(addr)));
                        std::future::ready(Ok::<_, std::convert::Infallible>(router))
                    },
                );
                axum::serve(tls, make_tls).await
            }
            None => std::future::pending().await,
        }
    };
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .context("Register SIGTERM handler")?;
    #[cfg(unix)]
    let term_signal = sigterm.recv();
    #[cfg(not(unix))]
    let term_signal = std::future::pending::<Option<()>>();
    tokio::select! {
        result = service => result?,
        result = ui_service => result?,
        _ = tokio::signal::ctrl_c() => {},
        _ = term_signal => {},
    }
    engine.shutdown().await;
    Ok(())
}

fn store_port(state: &std::sync::Arc<muteki_server::AppState>, port: u16) -> anyhow::Result<()> {
    state
        .store
        .put("system", "port", &serde_json::json!(port))
        .context("Record the bound service port")
}
