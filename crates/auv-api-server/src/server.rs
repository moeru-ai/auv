//! AUV daemon API server lifecycle and listener orchestration.

pub(crate) mod runner_grpc_proxy;
pub(crate) mod trace_context;

use std::fmt;
use std::net::{IpAddr, SocketAddr};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::authentication::Authenticator;
use crate::control::{Control, Pairing};
use crate::protocol::grpc::daemon::v1::{
  DeviceServiceGrpc, DiscoveryServiceGrpc, HealthServiceGrpc, PairingServiceGrpc, UserSessionServiceGrpc,
};
use crate::protocol::grpc::runtime::v1::{RunServiceGrpc, RunnerClassServiceGrpc, RunnerServiceGrpc};
use auv_api_proto::auv::api::daemon::v1::device_service_server::DeviceServiceServer;
use auv_api_proto::auv::api::daemon::v1::discovery_service_server::DiscoveryServiceServer;
use auv_api_proto::auv::api::daemon::v1::health_service_server::HealthServiceServer;
use auv_api_proto::auv::api::daemon::v1::pairing_service_server::PairingServiceServer;
use auv_api_proto::auv::api::daemon::v1::user_session_service_server::UserSessionServiceServer;
use auv_api_proto::auv::api::runtime::v1::run_service_server::RunServiceServer;
use auv_api_proto::auv::api::runtime::v1::runner_class_service_server::RunnerClassServiceServer;
use auv_api_proto::auv::api::runtime::v1::runner_service_server::RunnerServiceServer;
use axum::serve::ListenerExt;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer;
#[cfg(unix)]
use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;

/// Server-side endpoint on which the API accepts gRPC connections.
///
/// The transport decides the listener's authentication: owner-checked local
/// IPC trusts the daemon owner, and every TCP listener requires a paired Device
/// bearer. Loopback TCP is not owner identity on a multi-user host, so there is
/// intentionally no unauthenticated TCP variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListenEndpoint {
  /// Paired gRPC authenticated by an opaque Device bearer. Loopback addresses
  /// use the same policy, for example behind an SSH port forward.
  Remote {
    /// Host or address to bind.
    host: String,
    /// TCP port to bind.
    port: u16,
  },
  /// Local gRPC over a Unix domain socket.
  #[cfg(unix)]
  Unix {
    /// Unix-domain socket path.
    path: PathBuf,
  },
  /// Local gRPC over a Windows named pipe protected for its owner.
  #[cfg(windows)]
  NamedPipe {
    /// Pipe name below the local `\\.\pipe\` namespace.
    name: String,
  },
}

/// Protocol-listener configuration consumed by a server-side SDK backend.
#[derive(Clone)]
pub struct BindConfig {
  /// Instance identity supplied by the daemon lifecycle owner.
  pub id: String,
  /// Primary listener exposed by the server.
  pub listen: ListenEndpoint,
  /// Extra listeners that share the same daemon control plane.
  pub additional_listeners: Vec<ListenEndpoint>,
  /// Optional pairing backend used for enrollment and bearer authentication.
  pub pairing: Option<Arc<dyn Pairing>>,
  /// Optional inactivity deadline applied to daemon-owned runner supervision.
  pub daemon_idle_timeout: Option<std::time::Duration>,
  /// Optional quiet period after which the server stops: no admitted request
  /// (any listener, including proxied Runner traffic and open streams) has
  /// been in flight for this long. Independent of `daemon_idle_timeout`.
  pub idle_exit_after: Option<std::time::Duration>,
  /// How callers of the Unix socket or named-pipe listeners may prove
  /// themselves.
  pub local_auth_methods: Vec<crate::LocalAuthMethod>,
  /// How callers of the TCP listeners may prove themselves.
  pub remote_auth_methods: Vec<crate::RemoteAuthMethod>,
}

/// Resolved endpoint of a bound server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundEndpoint {
  /// Bound paired-bearer TCP address.
  Remote(SocketAddr),
  #[cfg(unix)]
  /// Bound caller-local Unix-domain socket path.
  Unix(PathBuf),
  #[cfg(windows)]
  /// Bound caller-local Windows named-pipe name.
  NamedPipe(String),
}

impl fmt::Display for BoundEndpoint {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Remote(address) => write!(f, "http://{address}"),
      #[cfg(unix)]
      Self::Unix(path) => write!(f, "unix://{}", path.display()),
      #[cfg(windows)]
      Self::NamedPipe(name) => write!(f, "npipe://./pipe/{name}"),
    }
  }
}

enum BoundListener {
  Tcp(TcpListener),
  #[cfg(unix)]
  Unix {
    listener: UnixListener,
    cleanup: UnixSocketCleanup,
  },
  #[cfg(windows)]
  NamedPipe {
    server: NamedPipeServer,
    name: String,
  },
}

/// Bound server whose endpoint is observable before serving begins.
// TODO(server-handle): a cloneable running-server control handle is deferred
// because current callers only need pre-serve endpoint inspection and injected
// cancellation; add it when an owner-approved runtime status, reload, or
// pause/resume operation needs that interface.
pub struct Server {
  id: String,
  endpoints: Vec<BoundEndpoint>,
  listeners: Vec<BoundListenerState>,
  daemon: Arc<dyn Control>,
  daemon_idle_timeout: Option<std::time::Duration>,
  idle_exit_after: Option<std::time::Duration>,
}

struct BoundListenerState {
  listener: BoundListener,
  authenticator: Authenticator,
}

impl Server {
  /// Binds protocol listeners, then asks the daemon SDK to construct the
  /// control backend with the concrete caller-local parent endpoint.
  pub async fn bind_with<F>(config: BindConfig, factory: F) -> Result<Self, String>
  where
    F: FnOnce(Option<String>) -> Result<Arc<dyn Control>, String>,
  {
    if config.id.is_empty() {
      return Err("daemon instance id is required".into());
    }
    let pairing = config.pairing;
    crate::authentication::validate_local_auth_methods(&config.local_auth_methods)?;
    crate::authentication::validate_remote_auth_methods(&config.remote_auth_methods)?;
    let local_auth_methods: Arc<[crate::LocalAuthMethod]> = config.local_auth_methods.into();
    let mut configured = Vec::with_capacity(1 + config.additional_listeners.len());
    configured.push(config.listen);
    configured.extend(config.additional_listeners);
    let mut endpoints = Vec::with_capacity(configured.len());
    let mut listeners = Vec::with_capacity(configured.len());
    for endpoint in configured {
      let (listener, endpoint, authenticator) = bind_listener(endpoint, pairing.clone(), &local_auth_methods).await?;
      endpoints.push(endpoint);
      listeners.push(BoundListenerState {
        listener,
        authenticator,
      });
    }

    // Executable Runners call back through owner-checked IPC; a paired TCP
    // listener would require them to hold a Device bearer.
    let parent_endpoint = owner_endpoint(&endpoints).map(ToString::to_string);
    let daemon = factory(parent_endpoint)?;
    Ok(Self {
      id: config.id,
      endpoints,
      listeners,
      daemon,
      daemon_idle_timeout: config.daemon_idle_timeout,
      idle_exit_after: config.idle_exit_after,
    })
  }

  /// Primary endpoint, retained for callers that configure one listener.
  pub fn endpoint(&self) -> &BoundEndpoint {
    self.endpoints.first().expect("bind always produces a primary endpoint")
  }

  /// Every endpoint that was bound atomically before readiness.
  pub fn endpoints(&self) -> &[BoundEndpoint] {
    &self.endpoints
  }

  /// Endpoint safe for caller-local discovery: the first owner-checked IPC
  /// listener, never a paired TCP endpoint.
  pub fn discovery_endpoint(&self) -> Option<&BoundEndpoint> {
    owner_endpoint(&self.endpoints)
  }

  /// Serves every listener until cancellation or one listener fails. One
  /// unexpected listener failure cancels the complete daemon instance.
  pub async fn serve(self, shutdown: CancellationToken) -> Result<(), String> {
    let daemon = self.daemon;
    let idle_shutdown =
      self.daemon_idle_timeout.map(|timeout| tokio::spawn(shutdown_when_daemon_idle(Arc::clone(&daemon), shutdown.clone(), timeout)));
    let activity = crate::middleware::activity::Activity::new();
    let quiet_shutdown = self
      .idle_exit_after
      .map(|timeout| tokio::spawn(crate::middleware::activity::shutdown_when_quiet(Arc::clone(&activity), shutdown.clone(), timeout)));
    let mut servers = tokio::task::JoinSet::new();
    for listener in self.listeners {
      let daemon = Arc::clone(&daemon);
      let id = self.id.clone();
      let listener_shutdown = shutdown.clone();
      let activity = Arc::clone(&activity);
      servers.spawn(async move { serve_listener(listener, daemon, id, activity, listener_shutdown).await });
    }

    let mut errors = Vec::new();
    while let Some(result) = servers.join_next().await {
      match result {
        Ok(Ok(())) if !shutdown.is_cancelled() => {
          errors.push("API listener stopped before daemon shutdown".to_string());
          shutdown.cancel();
        }
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
          errors.push(error);
          shutdown.cancel();
        }
        Err(error) => {
          errors.push(format!("API listener task failed: {error}"));
          shutdown.cancel();
        }
      }
    }
    shutdown.cancel();
    daemon.shutdown().await;
    if let Some(idle_shutdown) = idle_shutdown
      && let Err(error) = idle_shutdown.await
    {
      errors.push(format!("daemon idle task failed: {error}"));
    }
    if let Some(quiet_shutdown) = quiet_shutdown
      && let Err(error) = quiet_shutdown.await
    {
      errors.push(format!("daemon idle exit task failed: {error}"));
    }
    if errors.is_empty() {
      Ok(())
    } else {
      Err(errors.join("; "))
    }
  }
}

/// Returns the first listener whose transport proves the daemon owner.
fn owner_endpoint(endpoints: &[BoundEndpoint]) -> Option<&BoundEndpoint> {
  endpoints.iter().find(|endpoint| match endpoint {
    BoundEndpoint::Remote(_) => false,
    #[cfg(unix)]
    BoundEndpoint::Unix(_) => true,
    #[cfg(windows)]
    BoundEndpoint::NamedPipe(_) => true,
  })
}

async fn serve_listener(
  listener: BoundListenerState,
  daemon: Arc<dyn Control>,
  id: String,
  activity: Arc<crate::middleware::activity::Activity>,
  shutdown: CancellationToken,
) -> Result<(), String> {
  let authenticator = listener.authenticator;
  let pairing_service = PairingServiceGrpc::new(authenticator.pairing());
  let discovery_service = DiscoveryServiceGrpc::new(Arc::clone(&daemon));
  let health_service = HealthServiceGrpc { id: id.clone() };
  let device_service = DeviceServiceGrpc::new(Arc::clone(&daemon));
  let user_session_service = UserSessionServiceGrpc::new(Arc::clone(&daemon));
  let runner_service = RunnerServiceGrpc::new(Arc::clone(&daemon));
  let runner_class_service = RunnerClassServiceGrpc::new(Arc::clone(&daemon));
  let run_service = RunServiceGrpc::new(Arc::clone(&daemon));
  let grpc_routes = tonic::service::Routes::new(PairingServiceServer::new(pairing_service))
    .add_service(DiscoveryServiceServer::new(discovery_service))
    .add_service(HealthServiceServer::new(health_service))
    .add_service(DeviceServiceServer::new(device_service))
    .add_service(UserSessionServiceServer::new(user_session_service))
    .add_service(RunnerServiceServer::new(runner_service))
    .add_service(RunnerClassServiceServer::new(runner_class_service))
    .add_service(RunServiceServer::new(run_service))
    .into_axum_router()
    .fallback({
      let proxy = runner_grpc_proxy::RunnerGrpcProxy::new(Arc::clone(&daemon));
      move |request| {
        let proxy = proxy.clone();
        async move { proxy.forward(request).await }
      }
    });

  let mut authentication = crate::middleware::authentication::Builder::new();
  crate::rest::register_authentication(&mut authentication);
  authentication.public_grpc::<PairingServiceServer<PairingServiceGrpc>>("PairDevice");
  authentication.public_grpc::<HealthServiceServer<HealthServiceGrpc>>("Check");
  let authentication = authentication.build(authenticator.clone());

  let routes = crate::rest::router(Arc::clone(&daemon), authenticator, id)
    .fallback_service(grpc_routes)
    // Inside authentication: only admitted requests count as activity.
    .layer(axum::middleware::from_fn_with_state(activity, crate::middleware::activity::track))
    .layer(axum::middleware::from_fn_with_state(authentication, crate::middleware::authentication::authenticate))
    .layer(tower_http::cors::CorsLayer::permissive());

  match listener.listener {
    BoundListener::Tcp(listener) => {
      // NOTICE: A gRPC reply may end in short data and trailer writes. With
      // Nagle on, the trailer waits for the client's delayed ACK of the
      // previous packet (about 40 ms on Linux), which stalls interactive
      // capture fetches and input. This is the only TCP accept path in the
      // server; Unix sockets and named pipes have no Nagle. A connection that
      // cannot disable Nagle is still served, only slower, so the failure is
      // logged instead of dropping the connection.
      let listener = listener.tap_io(|socket| {
        if let Err(error) = socket.set_nodelay(true) {
          let peer = socket.peer_addr().ok();
          tracing::warn!(%error, ?peer, "could not disable Nagle on the remote API connection");
        }
      });
      axum::serve(listener, routes.into_make_service())
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .map_err(|error| format!("API server failed: {error}"))
    }
    #[cfg(unix)]
    BoundListener::Unix {
      listener,
      cleanup: _cleanup,
    } => tonic::transport::Server::builder()
      .accept_http1(true)
      .add_routes(routes.into())
      .serve_with_incoming_shutdown(UnixListenerStream::new(listener), shutdown.cancelled_owned())
      .await
      .map_err(|error| format!("API server failed: {error}")),
    #[cfg(windows)]
    BoundListener::NamedPipe { server, name } => {
      let incoming = futures_util::stream::try_unfold((server, name), |(server, name)| async move {
        server.connect().await?;
        // Create the next listening instance before yielding the connected one,
        // so a concurrent caller does not observe a gap in pipe availability.
        let next = create_named_pipe(&name, false)?;
        Ok::<_, std::io::Error>(Some((NamedPipeIo(server), (next, name))))
      });
      tonic::transport::Server::builder()
        .accept_http1(true)
        .add_routes(routes.into())
        .serve_with_incoming_shutdown(incoming, shutdown.cancelled_owned())
        .await
        .map_err(|error| format!("API server failed: {error}"))
    }
  }
}

async fn shutdown_when_daemon_idle(daemon: Arc<dyn Control>, shutdown: CancellationToken, timeout: std::time::Duration) {
  let poll_interval = timeout.min(std::time::Duration::from_secs(1));
  let mut interval = tokio::time::interval(poll_interval);
  interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  let mut idle_since = tokio::time::Instant::now();
  loop {
    tokio::select! {
      _ = shutdown.cancelled() => return,
      _ = interval.tick() => {
        if daemon.has_live_runners() {
          idle_since = tokio::time::Instant::now();
        } else if idle_since.elapsed() >= timeout {
          shutdown.cancel();
          return;
        }
      }
    }
  }
}

async fn bind_listener(
  endpoint: ListenEndpoint,
  pairing: Option<Arc<dyn Pairing>>,
  local_auth_methods: &Arc<[crate::LocalAuthMethod]>,
) -> Result<(BoundListener, BoundEndpoint, Authenticator), String> {
  Ok(match endpoint {
    ListenEndpoint::Remote { host, port } => {
      let bind_addr = resolve_remote_bind_addr(&host, port)?;
      let listener = TcpListener::bind(bind_addr).await.map_err(|error| format!("failed to bind remote API server {bind_addr}: {error}"))?;
      let local_address = listener.local_addr().map_err(|error| format!("failed to read remote API server address: {error}"))?;
      let pairing = pairing.ok_or_else(|| "remote API listener requires pairing".to_string())?;
      (BoundListener::Tcp(listener), BoundEndpoint::Remote(local_address), Authenticator::paired_bearer(pairing))
    }
    #[cfg(unix)]
    ListenEndpoint::Unix { path } => {
      let (listener, cleanup) = bind_unix(&path).await?;
      let owner_uid = cleanup.owner_uid;
      (
        BoundListener::Unix { listener, cleanup },
        BoundEndpoint::Unix(path),
        Authenticator::local(Some(owner_uid), Arc::clone(local_auth_methods), pairing),
      )
    }
    #[cfg(windows)]
    ListenEndpoint::NamedPipe { name } => {
      let server = create_named_pipe(&name, true).map_err(|error| format!("failed to bind API named pipe {name:?}: {error}"))?;
      (
        BoundListener::NamedPipe {
          server,
          name: name.clone(),
        },
        BoundEndpoint::NamedPipe(name),
        Authenticator::local(Arc::clone(local_auth_methods), pairing),
      )
    }
  })
}

#[cfg(windows)]
fn create_named_pipe(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
  if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')) {
    return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "named-pipe name contains unsupported characters"));
  }
  crate::windows_pipe::create_owner_only(&format!(r"\\.\pipe\{name}"), first)
}

#[cfg(windows)]
struct NamedPipeIo(NamedPipeServer);

#[cfg(windows)]
impl tokio::io::AsyncRead for NamedPipeIo {
  fn poll_read(
    mut self: std::pin::Pin<&mut Self>,
    context: &mut std::task::Context<'_>,
    buffer: &mut tokio::io::ReadBuf<'_>,
  ) -> std::task::Poll<std::io::Result<()>> {
    std::pin::Pin::new(&mut self.0).poll_read(context, buffer)
  }
}

#[cfg(windows)]
impl tokio::io::AsyncWrite for NamedPipeIo {
  fn poll_write(
    mut self: std::pin::Pin<&mut Self>,
    context: &mut std::task::Context<'_>,
    buffer: &[u8],
  ) -> std::task::Poll<std::io::Result<usize>> {
    std::pin::Pin::new(&mut self.0).poll_write(context, buffer)
  }

  fn poll_flush(mut self: std::pin::Pin<&mut Self>, context: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
    std::pin::Pin::new(&mut self.0).poll_flush(context)
  }

  fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, context: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
    std::pin::Pin::new(&mut self.0).poll_shutdown(context)
  }
}

#[cfg(windows)]
impl tonic::transport::server::Connected for NamedPipeIo {
  type ConnectInfo = ();

  fn connect_info(&self) -> Self::ConnectInfo {}
}

fn resolve_remote_bind_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
  let ip = host.parse::<IpAddr>().map_err(|error| format!("remote listen host must be an explicit IP address, got {host:?}: {error}"))?;
  Ok(SocketAddr::new(ip, port))
}

#[cfg(unix)]
async fn bind_unix(path: &Path) -> Result<(UnixListener, UnixSocketCleanup), String> {
  // A crashed or SIGKILL-ed daemon leaves its socket behind; reclaim it only
  // when it is this user's socket and nothing listens on it.
  crate::unix_socket::clear_stale(path, &format!("API Unix socket {}", path.display())).await?;
  let listener = crate::unix_socket::bind_private(path)?;
  let cleanup = UnixSocketCleanup::new(path)?;
  Ok((listener, cleanup))
}

#[cfg(unix)]
struct UnixSocketCleanup {
  path: PathBuf,
  device: u64,
  inode: u64,
  owner_uid: u32,
}

#[cfg(unix)]
impl UnixSocketCleanup {
  fn new(path: &Path) -> Result<Self, String> {
    use std::os::unix::fs::MetadataExt;
    let metadata =
      std::fs::symlink_metadata(path).map_err(|error| format!("failed to inspect API Unix socket {}: {error}", path.display()))?;
    Ok(Self {
      path: path.to_path_buf(),
      device: metadata.dev(),
      inode: metadata.ino(),
      owner_uid: metadata.uid(),
    })
  }
}

#[cfg(unix)]
impl Drop for UnixSocketCleanup {
  fn drop(&mut self) {
    use std::os::unix::fs::MetadataExt;
    let Ok(metadata) = std::fs::symlink_metadata(&self.path) else {
      return;
    };
    // NOTICE(unix-socket-cleanup): only unlink the exact filesystem object we
    // bound; another process may have replaced the path while shutdown raced.
    if metadata.dev() == self.device && metadata.ino() == self.inode {
      let _ = std::fs::remove_file(&self.path);
    }
  }
}
