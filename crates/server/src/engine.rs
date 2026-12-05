use crate::{
    AppState, access_api,
    channel_server::{
        ChannelRuntimeOptions, RemoteChannelConfig, RemoteChannelContext, RemoteChannelManager,
    },
    store::Store,
    web::WebConfig,
};
use anyhow::Context as _;
use axum::Router;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone, Debug, Default)]
pub struct EngineConfig {
    pub state_dir: PathBuf,
    pub managed_desktop: bool,
    pub desktop_control_token: Option<String>,
    pub maintenance: bool,
    pub import_from: Option<PathBuf>,
    pub import_only: bool,
    pub exposed_listener: bool,
    pub api_port_override: Option<u16>,
    pub ui_port_override: Option<u16>,
    pub runner_tls_listen: Option<SocketAddr>,
    pub runner_tls_cert: Option<PathBuf>,
    pub runner_tls_key: Option<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub ui_https: bool,
    pub channel_listen: Option<String>,
    pub channel_transport: Option<String>,
    pub channel_unix: Option<PathBuf>,
    pub channel_cert: Option<PathBuf>,
    pub channel_key: Option<PathBuf>,
    pub channel_public_host: Option<String>,
    pub exposure_bind_label: Option<String>,
    pub disable_local_runner: bool,
}

pub struct HeadlessEngine {
    state_dir: PathBuf,
    state: Arc<AppState>,
    access: Arc<access_api::Access>,
    router: Router,
    desktop_control_token: Option<String>,
    managed_desktop: bool,
    mcp_port: Option<u16>,
    runtime: tokio::runtime::Handle,
    shutdown_tx: watch::Sender<bool>,
    runner_supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
    background_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

pub fn run_import(state_dir: &Path, source: &Path) -> anyhow::Result<Value> {
    std::fs::create_dir_all(state_dir).context("Create local state directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(state_dir)?.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let canonical_state_dir = state_dir.canonicalize()?;
    let store =
        Store::open(canonical_state_dir.join("muteki.sqlite")).context("Open local database")?;
    crate::legacy_chat_import::upgrade_attachment_references(&store)
        .context("Upgrade imported attachment references")?;
    crate::runtime_api::adopt_discovered_agents(&store)
        .context("Keep discovered agent runtimes added")?;
    store.put(
        "system",
        "state_dir",
        &serde_json::json!(&canonical_state_dir),
    )?;
    run_import_with_store(&store, &canonical_state_dir, source)
}

fn run_import_with_store(
    store: &Store,
    state_dir: &Path,
    source: &Path,
) -> anyhow::Result<Value> {
    crate::account_material::recover(store, state_dir)
        .context("Recover credential material transactions")?;
    let summary = crate::import::run(source, state_dir, store)?;
    let history = crate::history_import::run(source, state_dir, store)?;
    let chat = crate::legacy_chat_import::run(state_dir, store)?;
    Ok(json!({
        "credentials": summary,
        "history": history,
        "chat": chat,
    }))
}

impl HeadlessEngine {
    pub async fn boot(config: EngineConfig) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Handle::current();
        crate::system_api::configure_desktop(
            config.managed_desktop,
            config.desktop_control_token.clone(),
        );
        std::fs::create_dir_all(&config.state_dir).context("Create local state directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&config.state_dir)?.permissions().mode() & 0o777 != 0o700 {
                std::fs::set_permissions(
                    &config.state_dir,
                    std::fs::Permissions::from_mode(0o700),
                )?;
            }
        }
        let canonical_state_dir = config.state_dir.canonicalize()?;
        crate::shell_env::init_from_cache(&canonical_state_dir);
        crate::host_process::sync_runtime_caches();

        let store =
            Store::open(canonical_state_dir.join("muteki.sqlite")).context("Open local database")?;
        crate::legacy_chat_import::upgrade_attachment_references(&store)
            .context("Upgrade imported attachment references")?;
        crate::runtime_api::adopt_discovered_agents(&store)
            .context("Keep discovered agent runtimes added")?;
        store.put(
            "system",
            "state_dir",
            &serde_json::json!(&canonical_state_dir),
        )?;

        if let Some(source) = config.import_from.as_deref() {
            let summary = run_import_with_store(&store, &canonical_state_dir, source)?;
            println!("{summary}");
        }

        let saved_channel_cfg = match store
            .get("channel_config", "listener")
            .map_err(|e| anyhow::anyhow!("{e}"))?
        {
            Some(v) => serde_json::from_value::<RemoteChannelConfig>(v)
                .unwrap_or_else(|_| RemoteChannelConfig::default()),
            None => RemoteChannelConfig::default(),
        };
        let effective_channel_cfg = if config.channel_listen.is_some()
            || config.channel_transport.is_some()
            || config.channel_public_host.is_some()
        {
            RemoteChannelConfig {
                enabled: config.channel_listen.is_some() || saved_channel_cfg.enabled,
                listen: config
                    .channel_listen
                    .clone()
                    .unwrap_or_else(|| saved_channel_cfg.listen.clone()),
                transport: config
                    .channel_transport
                    .clone()
                    .unwrap_or_else(|| saved_channel_cfg.transport.clone()),
                public_host: config
                    .channel_public_host
                    .clone()
                    .or(saved_channel_cfg.public_host.clone()),
            }
        } else {
            saved_channel_cfg
        };
        let channel_exposed = effective_channel_cfg.enabled
            && effective_channel_cfg
                .listen
                .trim()
                .parse::<SocketAddr>()
                .is_ok_and(|addr| !addr.ip().is_loopback());

        let access = access_api::Access::from_env_with_ui(
            &canonical_state_dir,
            store.installation_id()?,
            config.exposed_listener,
            config.ui_port_override,
        )?;
        let bind_label = config
            .exposure_bind_label
            .as_deref()
            .unwrap_or("0.0.0.0");
        access.check_exposure(bind_label)?;
        if channel_exposed
            && !access
                .enabled()
                .map_err(|(_, axum::Json(e))| anyhow::anyhow!("{e}"))?
        {
            anyhow::bail!(
                "Refusing to start: non-loopback channel bind {} requires an access password. Set MUTEKI_WEB_PASSWORD, or configure a password in Settings on loopback first.",
                effective_channel_cfg.listen
            );
        }

        let state = Arc::new(AppState::new(store));
        let draining = config.maintenance
            || std::env::var("MUTEKI_DESKTOP_MAINTENANCE").is_ok_and(|v| v == "1");
        state.admission.set_draining(draining);
        crate::network_proxy::refresh(&state);
        let runner_supervisor = if config.disable_local_runner {
            None
        } else {
            crate::runner::configure_local(&canonical_state_dir).map_err(anyhow::Error::msg)?;
            crate::runner::supervise_local(canonical_state_dir.clone())
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut background_tasks = Vec::new();

        if let Some(address) = config.runner_tls_listen {
            let cert = config
                .runner_tls_cert
                .as_deref()
                .context("Missing runner TLS cert")?;
            let key = config
                .runner_tls_key
                .as_deref()
                .context("Missing runner TLS key")?;
            let listener =
                crate::runner_remote::transport::Listener::bind(address, cert, key).await?;
            state.runner_listener.set_external(address);
            let runner_router = crate::runner_remote::transport::router(state.clone());
            let mut rx = shutdown_rx.clone();
            background_tasks.push(tokio::spawn(async move {
                let shutdown = async move {
                    let _ = rx.wait_for(|stop| *stop).await;
                };
                if let Err(error) = axum::serve(listener, runner_router)
                    .with_graceful_shutdown(shutdown)
                    .await
                {
                    tracing::error!(%error, "Runner TLS listener stopped");
                }
            }));
        } else {
            let saved = state.clone();
            background_tasks.push(tokio::spawn(async move {
                saved.runner_listener.start_saved(saved.clone()).await;
            }));
        }

        let mcp_port = if config.api_port_override.is_none() {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .context("Bind internal loopback MCP gateway")?;
            let addr = listener.local_addr()?;
            state
                .store
                .put("system", "port", &serde_json::json!(addr.port()))
                .context("Record internal MCP gateway port")?;
            let mcp_router = crate::capability_gateway::router()
                .merge(crate::operations_api::mcp_gateway_router())
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::business::gate,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    crate::system_api::write_gate,
                ))
                .layer(axum::Extension(access.clone()))
                .layer(axum::middleware::from_fn_with_state(
                    access.clone(),
                    access_api::gate,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    access.clone(),
                    crate::local_origin,
                ))
                .with_state(state.clone());
            let mut rx = shutdown_rx.clone();
            background_tasks.push(tokio::spawn(async move {
                let shutdown = async move {
                    let _ = rx.wait_for(|stop| *stop).await;
                };
                if let Err(error) = axum::serve(
                    listener,
                    mcp_router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(shutdown)
                .await
                {
                    tracing::error!(%error, "Internal loopback MCP gateway stopped");
                }
            }));
            Some(addr.port())
        } else {
            None
        };

        let router = crate::app_with_web(
            state.clone(),
            access.clone(),
            WebConfig {
                web_dir: config.web_dir.clone(),
                ui_port: config.ui_port_override,
            },
            config.api_port_override.or(mcp_port).unwrap_or(8100),
        );

        state
            .channel_manager
            .set_runtime_options(ChannelRuntimeOptions {
                state_dir: Some(canonical_state_dir.clone()),
                desktop_control_token: config.desktop_control_token.clone(),
                ui_port: config.ui_port_override,
                ui_https: config.ui_https,
                unix_path: config.channel_unix.clone(),
                cert_path: config.channel_cert.clone(),
                key_path: config.channel_key.clone(),
            });

        if effective_channel_cfg.enabled || config.channel_unix.is_some() {
            let ctx = RemoteChannelContext {
                state_dir: canonical_state_dir.clone(),
                state: state.clone(),
                access: access.clone(),
                router: router.clone(),
                desktop_control_token: config.desktop_control_token.clone(),
                ui_port: config.ui_port_override,
                ui_https: config.ui_https,
                unix_path: config.channel_unix.clone(),
                cert_path: config.channel_cert.clone(),
                key_path: config.channel_key.clone(),
            };
            state
                .channel_manager
                .apply(&ctx, &effective_channel_cfg)
                .await
                .map_err(anyhow::Error::msg)?;
        }

        if std::env::var("MUTEKI_DESKTOP_SHELL_DISCOVERY_PENDING")
            .ok()
            .as_deref()
            == Some("1")
        {
            crate::host_process::spawn_background_refresh(
                Some(state.clone()),
                canonical_state_dir.clone(),
                Duration::from_secs(10),
            );
        } else {
            crate::host_process::spawn_background_refresh(
                Some(state.clone()),
                canonical_state_dir.clone(),
                Duration::ZERO,
            );
        }

        if !state.admission.draining() {
            let activation = state.clone();
            background_tasks.push(tokio::spawn(async move {
                if let Err(error) = crate::lifecycle::activate(activation).await {
                    tracing::error!(%error, "Service activation failed");
                }
            }));
        }

        let mut flush_rx = shutdown_rx.clone();
        let flush_state = state.clone();
        background_tasks.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let s = flush_state.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::runs::flush_expired_pending_events(&s, Duration::from_secs(2));
                        })
                        .await;
                    }
                    _ = async { let _ = flush_rx.wait_for(|stop| *stop).await; } => {
                        let s = flush_state.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::runs::flush_all_pending_events(&s);
                        })
                        .await;
                        break;
                    }
                }
            }
        }));

        Ok(Self {
            state_dir: canonical_state_dir,
            state,
            access,
            router,
            desktop_control_token: config.desktop_control_token,
            managed_desktop: config.managed_desktop,
            mcp_port,
            runtime,
            shutdown_tx,
            runner_supervisor: Mutex::new(runner_supervisor),
            background_tasks: Mutex::new(background_tasks),
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn state(&self) -> &Arc<AppState> {
        &self.state
    }

    pub fn access(&self) -> &Arc<access_api::Access> {
        &self.access
    }

    pub fn router(&self) -> &Router {
        &self.router
    }

    pub fn channel_manager(&self) -> &Arc<RemoteChannelManager> {
        &self.state.channel_manager
    }

    pub fn desktop_control_token(&self) -> Option<&str> {
        self.desktop_control_token.as_deref()
    }

    pub fn mcp_port(&self) -> Option<u16> {
        self.mcp_port
    }

    pub async fn connect_in_process_pipe_async(&self) -> anyhow::Result<muteki_channel::Client> {
        let (client_stream, server_stream) = muteki_channel::InProcessPipe::pair(256 * 1024);
        let handler = Arc::new(crate::channel_server::ServerChannelHandler::new(
            self.router.clone(),
            self.state.clone(),
            self.access.clone(),
        ));
        let server_cfg = muteki_channel::ServerConfig {
            transport: "pipe",
            is_in_process: true,
            peer_addr: None,
            desktop_control_token: self.desktop_control_token.clone(),
            enable_zstd: false,
            ..Default::default()
        };
        self.runtime.spawn(async move {
            let _ = muteki_channel::Server::serve(server_stream, handler, server_cfg).await;
        });
        let client_cfg = muteki_channel::ClientConfig {
            transport_name: "pipe".into(),
            enable_zstd: false,
            desktop_control_token: self.desktop_control_token.clone(),
            peer_label: "muteki-desktop-pipe".into(),
            ..Default::default()
        };
        muteki_channel::Client::connect(client_stream, client_cfg)
            .await
            .map_err(|e| anyhow::anyhow!("In-process pipe connect failed: {e}"))
    }

    pub fn connect_in_process_pipe(&self) -> anyhow::Result<muteki_channel::Client> {
        match tokio::runtime::Handle::try_current() {
            Err(_) => self.runtime.block_on(self.connect_in_process_pipe_async()),
            Ok(current)
                if matches!(
                    current.runtime_flavor(),
                    tokio::runtime::RuntimeFlavor::MultiThread
                ) =>
            {
                tokio::task::block_in_place(|| {
                    self.runtime.block_on(self.connect_in_process_pipe_async())
                })
            }
            Ok(_) => anyhow::bail!(
                "connect_in_process_pipe cannot block inside a current_thread Tokio runtime; call connect_in_process_pipe_async().await"
            ),
        }
    }

    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = self
            .runner_supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
        self.state.channel_manager.shutdown().await;
        let tasks = {
            let mut guard = self
                .background_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for mut task in tasks {
            if tokio::time::timeout(Duration::from_secs(2), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        self.state.extension_host.shutdown().await;
        self.state.agents.close_all().await;
        let flush_state = self.state.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::runs::flush_all_pending_events(&flush_state);
        })
        .await;
        self.state.computer.close().await;
        self.state.browser.close().await;
        if let Some(registry) = self.state.plugins.opened() {
            registry.close().await;
        }
        if self.managed_desktop {
            let _ = crate::runner::stop_local().await;
        }
        crate::runner::clear_local();
    }
}
