use std::any::Any;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use auv_tracing::ArtifactMetadata;
use clap::{Arg, ArgAction, Command, FromArgMatches, error::ErrorKind};
use serde::Serialize;
use serde::de::{DeserializeOwned, IntoDeserializer, Visitor, value::MapDeserializer};

use crate::InvokeReport;
use crate::support::{CommandRole, CommandSupport, RunnerSupport};

pub type InvokeCommandFuture = std::pin::Pin<Box<dyn std::future::Future<Output = InvokeExecutionResult> + Send + 'static>>;
pub type InvokeCommandHandler = fn(InvokeCommandInput) -> InvokeCommandFuture;
type InvokeCommandParser = fn(&'static str, &'static str, TargetPolicy, &[String]) -> Result<InvokeCommandCliParse, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvokeCommandCliParse {
  Help,
  Invoke {
    target: Option<crate::ExecutionTarget>,
    inputs: BTreeMap<String, String>,
    typed_args: TypedInvokeArgs,
    store_root: Option<PathBuf>,
    dry_run: bool,
    json: bool,
    detail: bool,
    wide: bool,
    overlay_enabled: bool,
  },
}

/// Type-erased command-local clap arguments carried from CLI parsing to the
/// registered handler without converting them back through protocol strings.
#[derive(Clone)]
pub struct TypedInvokeArgs(Arc<dyn Any + Send + Sync>);

impl std::fmt::Debug for TypedInvokeArgs {
  fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    formatter.write_str("TypedInvokeArgs(..)")
  }
}

impl PartialEq for TypedInvokeArgs {
  fn eq(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.0, &other.0)
  }
}

impl Eq for TypedInvokeArgs {}

impl TypedInvokeArgs {
  fn new<T: Any + Send + Sync>(args: T) -> Self {
    Self(Arc::new(args))
  }

  pub(crate) fn get<T: Any>(&self) -> Option<&T> {
    self.0.downcast_ref()
  }
}

/// Cloneable cancellation shared by one frontend dispatch and its typed command.
#[derive(Clone, Debug)]
pub struct InvokeCancellation {
  token: Arc<tokio_util::sync::CancellationToken>,
}

impl InvokeCancellation {
  pub fn new() -> Self {
    Self {
      token: Arc::new(tokio_util::sync::CancellationToken::new()),
    }
  }

  pub fn from_token(token: tokio_util::sync::CancellationToken) -> Self {
    Self {
      token: Arc::new(token),
    }
  }

  pub fn cancel(&self) {
    self.token.cancel();
  }

  pub fn is_cancelled(&self) -> bool {
    self.token.is_cancelled()
  }

  pub fn check(&self) -> Result<(), InvokeCancelled> {
    if self.is_cancelled() {
      Err(InvokeCancelled)
    } else {
      Ok(())
    }
  }

  pub async fn cancelled(&self) {
    self.token.cancelled().await;
  }
}

impl Default for InvokeCancellation {
  fn default() -> Self {
    Self::new()
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invoke cancelled")]
pub struct InvokeCancelled;

#[derive(Clone, Debug)]
pub struct InvokeCommandInput {
  pub command_id: String,
  pub target: Option<crate::ExecutionTarget>,
  pub inputs: BTreeMap<String, String>,
  pub typed_args: Option<TypedInvokeArgs>,
  pub dry_run: bool,
  pub cancellation: InvokeCancellation,
}

impl InvokeCommandInput {
  pub fn required_input(&self, name: &str) -> Result<&str, String> {
    self
      .inputs
      .get(name)
      .map(String::as_str)
      .filter(|value| !value.trim().is_empty())
      .ok_or_else(|| format!("{} requires --{name}", self.command_id))
  }

  pub fn application_target(&self) -> Result<Option<&str>, String> {
    match self.target.as_ref() {
      Some(crate::ExecutionTarget::Application { id }) => Ok(Some(id)),
      Some(crate::ExecutionTarget::Window { .. }) => Err(format!("{} requires an app: target, not window:", self.command_id)),
      Some(crate::ExecutionTarget::Display { .. }) => Err(format!("{} requires an app: target, not display:", self.command_id)),
      None => Ok(self.inputs.get("target").map(String::as_str).filter(|value| !value.trim().is_empty())),
    }
  }

  /// Resolves the shared invoke presentation policy. Overlay presentation is
  /// enabled unless a frontend explicitly supplies `--no-overlay` or
  /// `--overlay false`.
  pub fn overlay_enabled(&self) -> Result<bool, String> {
    self.inputs.get("overlay").map_or(Ok(true), |value| {
      value.parse::<bool>().map_err(|error| format!("{} received invalid --overlay value {value:?}: {error}", self.command_id))
    })
  }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InvokeCommandOutput {
  pub report: Option<InvokeReport>,
  result: Option<serde_json::Value>,
  artifacts: Vec<ArtifactMetadata>,
}

impl InvokeCommandOutput {
  pub fn completed() -> Self {
    Self::default()
  }

  pub fn from_result<T>(result: &T) -> Result<Self, String>
  where
    T: serde::Serialize + ?Sized,
  {
    Ok(Self {
      report: None,
      result: Some(serde_json::to_value(result).map_err(|error| format!("failed to serialize invoke result: {error}"))?),
      artifacts: Vec::new(),
    })
  }

  pub fn with_report(mut self, report: InvokeReport) -> Self {
    self.report = Some(report);
    self
  }

  /// Attaches artifacts that are part of the direct command result.
  pub fn with_artifacts(mut self, artifacts: impl IntoIterator<Item = ArtifactMetadata>) -> Self {
    self.artifacts.extend(artifacts);
    self
  }

  pub fn artifacts(&self) -> &[ArtifactMetadata] {
    &self.artifacts
  }

  /// Returns the direct typed operation result encoded for frontend transport.
  pub fn result(&self) -> Option<&serde_json::Value> {
    self.result.as_ref()
  }
}

pub type InvokeCommandResult = Result<InvokeCommandOutput, String>;

/// Frontend execution failure. Existing handler helpers may still return text;
/// target and driver boundaries retain machine-readable categories here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct InvokeFailure {
  pub code: FailureCode,
  pub message: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub keyboard_progress: Option<auv_driver::KeyboardInputProgress>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub input_progress: Option<auv_driver::InputActionProgress>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
  CommandFailed,
  InvalidTarget,
  NotFound,
  Unsupported,
  PermissionDenied,
  InvalidInput,
  StaleUiReference,
  RoleMismatch,
  FailedPrecondition,
  Backend,
}

impl InvokeFailure {
  pub fn new(code: FailureCode, message: impl Into<String>) -> Self {
    Self {
      code,
      message: message.into(),
      keyboard_progress: None,
      input_progress: None,
    }
  }
}

// TODO(invoke-driver-failure-migration): legacy non-keyboard helpers retain
// command_failed until their owner approves preserving typed errors end to end.
impl From<String> for InvokeFailure {
  fn from(message: String) -> Self {
    Self::new(FailureCode::CommandFailed, message)
  }
}

impl From<auv_driver::DriverError> for InvokeFailure {
  fn from(error: auv_driver::DriverError) -> Self {
    use auv_driver::DriverError;
    let message = error.to_string();
    let code = match error {
      DriverError::InputAction { cause, progress } => {
        let mut failure = Self::from(*cause);
        failure.message = message;
        if progress.validate().is_ok() {
          failure.input_progress = Some(progress);
        }
        return failure;
      }
      DriverError::Unsupported { .. } => FailureCode::Unsupported,
      DriverError::NotFound { .. } => FailureCode::NotFound,
      DriverError::PermissionDenied { .. } => FailureCode::PermissionDenied,
      DriverError::InvalidInput { .. } => FailureCode::InvalidInput,
      DriverError::StaleUiReference { .. } => FailureCode::StaleUiReference,
      DriverError::RoleMismatch { .. } => FailureCode::RoleMismatch,
      DriverError::FailedPrecondition { .. } => FailureCode::FailedPrecondition,
      DriverError::Backend { .. } => FailureCode::Backend,
    };
    Self::new(code, message)
  }
}

impl From<auv_driver::KeyboardInputError> for InvokeFailure {
  fn from(error: auv_driver::KeyboardInputError) -> Self {
    let message = error.to_string();
    let mut failure = Self::from(error.cause);
    failure.message = message;
    failure.keyboard_progress = Some(error.progress);
    failure
  }
}

/// Failure-code classification shared by every Runner-route error that exposes
/// a protocol-neutral transport category. `None` means the error carried no
/// transport category, which is no more specific than `backend`.
fn client_failure_code(kind: Option<auv::error::ClientErrorKind>) -> FailureCode {
  use auv::error::ClientErrorKind;
  match kind {
    Some(ClientErrorKind::NotFound) => FailureCode::NotFound,
    Some(ClientErrorKind::Unsupported) => FailureCode::Unsupported,
    Some(ClientErrorKind::Unauthorized) => FailureCode::PermissionDenied,
    Some(ClientErrorKind::InvalidRequest) => FailureCode::InvalidInput,
    Some(ClientErrorKind::Conflict | ClientErrorKind::Ambiguous) => FailureCode::StaleUiReference,
    _ => FailureCode::Backend,
  }
}

impl From<auv::client::runner::CapabilityError> for InvokeFailure {
  fn from(error: auv::client::runner::CapabilityError) -> Self {
    let mut failure = Self::new(client_failure_code(error.client_kind()), error.to_string());
    match error {
      auv::client::runner::CapabilityError::KeyboardInput { progress, .. } => failure.keyboard_progress = Some(progress),
      auv::client::runner::CapabilityError::InputAction { progress, .. } => {
        if progress.validate().is_ok() {
          failure.input_progress = Some(progress);
        }
      }
      _ => {}
    }
    failure
  }
}

impl From<auv::client::PlacementError> for InvokeFailure {
  fn from(error: auv::client::PlacementError) -> Self {
    use auv::client::PlacementError;
    match error {
      // Daemon control RPCs fail with the same transport categories as
      // capability RPCs, so they share the classification.
      PlacementError::Client(error) => Self::new(client_failure_code(Some(error.kind())), error.to_string()),
      PlacementError::Context(context) => match &context {
        // The two context-resolution steps that wrap a daemon control RPC
        // failure classify with the same shared rule; the ContextError Display
        // keeps each step's own wording ("paired daemon ListDevices failed:
        // ...", "failed to look up Run on <location>: ...").
        auv::ContextError::RemoteDeviceList(error) | auv::ContextError::RunLookup { error, .. } => {
          Self::new(client_failure_code(Some(error.kind())), context.to_string())
        }
        // The selected Run does not exist on any reachable daemon; the type
        // states exactly that, so it classifies as not found.
        auv::ContextError::RunNotFound(_) => Self::new(FailureCode::NotFound, context.to_string()),
        // TODO(runner-placement-failure-codes): the free-form Context
        // variants below keep command_failed; see the marker on the final arm.
        _ => Self::from(context.to_string()),
      },
      // Runner placement re-surfaces capability failures; reuse the shared
      // conversion so keyboard progress survives.
      PlacementError::Capability(error) => error.into(),
      // TODO(runner-placement-failure-codes): Selection, ContextEnvironment,
      // and Cleanup mix unknown ids, environment problems, and compound
      // cleanup text, and the remaining placement-semantic Context variants
      // (RunAmbiguous, DeviceSelectionAmbiguous, DeviceNotConfigured) need a
      // multiple-matches-versus-configuration distinction the current codes
      // do not carry — classifying them is an owner decision, not a guess.
      // They keep command_failed until an owner-approved slice classifies
      // them.
      other => Self::from(other.to_string()),
    }
  }
}

pub type InvokeExecutionResult = Result<InvokeCommandOutput, InvokeFailure>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InvokeNamespace {
  Display,
  Window,
  Input,
  /// App-local commands, such as `app.textedit.document.write`.
  App,
  Application,
  Permission,
  Accessibility,
  Media,
  Game,
  Overlay,
  Fixture,
  Scan,
}

impl InvokeNamespace {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Display => "display",
      Self::Window => "window",
      Self::Input => "input",
      Self::App => "app",
      Self::Application => "application",
      Self::Permission => "permission",
      Self::Accessibility => "accessibility",
      Self::Media => "media",
      Self::Game => "game",
      Self::Overlay => "overlay",
      Self::Fixture => "fixture",
      Self::Scan => "scan",
    }
  }
}

#[derive(Clone, Debug)]
pub struct InvokeCommand {
  pub id: &'static str,
  pub namespace: InvokeNamespace,
  pub description: &'static str,
  pub target: TargetPolicy,
  /// Where the direct local path exists, declared by the command and shown by help and MCP metadata.
  pub support: CommandSupport,
  /// How the command relates to the selected-Runner route; required on every
  /// registered command. See [`crate::support::RunnerSupport`].
  pub runner: RunnerSupport,
  pub role: CommandRole,
  typed_command: fn(&'static str, &'static str) -> Command,
  typed_parse: InvokeCommandParser,
  handler: InvokeCommandHandler,
}

/// Target constraints shared by handler validation, CLI help, and MCP metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetPolicy {
  #[default]
  Forbidden,
  OptionalApplication,
  RequiredApplication,
  OptionalKeyboard,
  OptionalPoint,
  /// Optional window selection: an app (its main visible window), an exact
  /// window id, or omitted to select by title or the frontmost application.
  OptionalWindow,
  /// Window-bound input that needs a concrete window: an app (its main visible
  /// window) or an exact window id.
  RequiredWindow,
}

impl TargetPolicy {
  pub fn accepted_types(self) -> &'static [&'static str] {
    match self {
      Self::Forbidden => &[],
      Self::OptionalApplication | Self::RequiredApplication => &["application"],
      Self::OptionalKeyboard => &["application", "window"],
      Self::OptionalPoint => &["application", "window", "display"],
      Self::OptionalWindow | Self::RequiredWindow => &["application", "window"],
    }
  }
  pub fn required(self) -> bool {
    matches!(self, Self::RequiredApplication | Self::RequiredWindow)
  }

  pub fn help(self) -> &'static str {
    match self {
      Self::Forbidden => "Target forbidden; this command operates without target selection.",
      Self::OptionalApplication => "Optional app:<application-id> (bare ids accepted); window and display targets are unsupported.",
      Self::RequiredApplication => {
        "Required app:<application-id> (the id window.list reports: a bundle id on macOS, an executable name on Windows; bare ids accepted); window and display targets are unsupported."
      }
      Self::OptionalKeyboard => {
        "Optional app:<application-id> (bare ids accepted) or window:<window-id>. Default foreground-preferred activates the app; a window target also requires exact window focus. Background policies do not activate or fall back to foreground. Does not establish text-control focus. Without target, uses current foreground focus. Display targets are unsupported."
      }
      Self::OptionalPoint => {
        "Optional app:<application-id>, window:<window-id>, or display:<display-id>; coordinate basis defaults from target. Bare values select an application."
      }
      Self::OptionalWindow => {
        "Optional app:<application-id> (its main visible window; bare ids accepted) or window:<window-id>. Without target, selects by --title or the frontmost application. Display targets are unsupported."
      }
      Self::RequiredWindow => {
        "Required app:<application-id> (its main visible window; bare ids accepted) or window:<window-id>; coordinates are window-local. Display targets are unsupported."
      }
    }
  }

  pub fn validate(self, input: &InvokeCommandInput) -> Result<(), String> {
    use crate::ExecutionTarget;
    let target = input.target.as_ref();
    let valid = match (self, target) {
      (Self::RequiredApplication | Self::RequiredWindow, None) => false,
      (_, None) => true,
      (Self::OptionalPoint, Some(_)) => true,
      (
        Self::OptionalKeyboard | Self::OptionalWindow | Self::RequiredWindow,
        Some(ExecutionTarget::Application { .. } | ExecutionTarget::Window { .. }),
      ) => true,
      (Self::OptionalApplication | Self::RequiredApplication, Some(ExecutionTarget::Application { .. })) => true,
      _ => false,
    };
    if !valid {
      return Err(match (self, target) {
        (Self::RequiredApplication, None) => format!("{} requires --target app:", input.command_id),
        (Self::RequiredWindow, None) => format!("{} requires --target app: or window:", input.command_id),
        (Self::Forbidden, _) => format!("{} forbids --target", input.command_id),
        (_, Some(target)) => {
          let kind = match target {
            ExecutionTarget::Application { .. } => "app",
            ExecutionTarget::Window { .. } => "window",
            ExecutionTarget::Display { .. } => "display",
          };
          format!("{} does not support {kind}: targets; accepted target types: {}", input.command_id, self.accepted_types().join(", "))
        }
        _ => unreachable!("only invalid combinations are reported"),
      });
    }
    if let Some(target) = target {
      let id = match target {
        ExecutionTarget::Application { id } | ExecutionTarget::Window { id } | ExecutionTarget::Display { id } => id,
      };
      if id.trim().is_empty() {
        return Err(format!("{}: target id cannot be empty", input.command_id));
      }
    }
    Ok(())
  }
}

impl InvokeCommand {
  pub fn with_target(mut self, target: TargetPolicy) -> Self {
    self.target = target;
    self
  }

  /// The selected-Runner route's per-platform cells, or `None` when the command
  /// has no Runner route. Help and MCP metadata render from these cells, so
  /// every surface states the same route facts.
  pub fn runner_cells(&self) -> Option<CommandSupport> {
    self.runner.cells(self.support)
  }

  pub fn with_role(mut self, role: CommandRole) -> Self {
    self.role = role;
    self
  }

  /// Runs the command on the local driver inside one recorded command span;
  /// see [`crate::trace`].
  pub fn invoke(&self, input: InvokeCommandInput) -> InvokeCommandFuture {
    let command = self.clone();
    Box::pin(crate::trace::record_command(input, crate::trace::Execution::Local, move |input| {
      if let Err(error) = input.cancellation.check() {
        return Box::pin(async move { Err(error.to_string().into()) }) as InvokeCommandFuture;
      }
      if let Err(failure) = command.validate(&input) {
        return Box::pin(async move { Err(failure) });
      }
      (command.handler)(input)
    }))
  }

  /// Checks the target and the protocol input keys before any frontend runs
  /// the command locally or routes it to a Runner.
  pub fn validate(&self, input: &InvokeCommandInput) -> Result<(), InvokeFailure> {
    self.target.validate(input).map_err(|message| InvokeFailure::new(FailureCode::InvalidTarget, message))?;
    self.validate_input_keys(input).map_err(|message| InvokeFailure::new(FailureCode::InvalidInput, message))
  }

  /// Rejects protocol input keys that the command does not declare.
  ///
  /// Protocol callers (MCP, Runner, library) pass `inputs` as a free-form map
  /// that serde decodes leniently, so a misspelled or invented key such as
  /// `timeout` was dropped and the command ran with its default. CLI calls
  /// carry clap-parsed `typed_args`, which clap already checked.
  fn validate_input_keys(&self, input: &InvokeCommandInput) -> Result<(), String> {
    if input.typed_args.is_some() {
      return Ok(());
    }
    let mut accepted = self.input_arguments().iter().map(input_key).collect::<Vec<_>>();
    // NOTICE: `target` stays accepted as an input key because
    // `InvokeCommandInput::application_target` falls back to it when a protocol
    // caller leaves the top-level target empty.
    if self.target != TargetPolicy::Forbidden {
      accepted.push("target".to_string());
    }
    // `overlay` is the protocol spelling of `--no-overlay` (see `crate::parse_cli`);
    // it is a presentation switch, so error messages do not advertise it.
    let unknown = input.inputs.keys().filter(|key| *key != "overlay" && !accepted.contains(key)).map(String::as_str).collect::<Vec<_>>();
    if unknown.is_empty() {
      return Ok(());
    }
    Err(format!(
      "{} does not accept input {}; accepted inputs: {}",
      self.id,
      unknown.join(", "),
      if accepted.is_empty() {
        "none".to_string()
      } else {
        accepted.join(", ")
      },
    ))
  }

  /// The command-local arguments a protocol caller may pass as `inputs`,
  /// each keyed by [`input_key`].
  pub fn input_arguments(&self) -> Vec<Arg> {
    self.clap_command().get_arguments().filter(|argument| argument.get_id() != "help").cloned().collect()
  }

  pub fn clap_command(&self) -> Command {
    (self.typed_command)(self.id, self.description)
  }

  pub fn parse_cli_args(&self, arguments: &[String]) -> Result<InvokeCommandCliParse, String> {
    (self.typed_parse)(self.id, self.description, self.target, arguments)
  }
}

/// The protocol `inputs` key of a command argument: its long name, or its id
/// for a positional argument. The MCP catalog and input validation share it.
pub fn input_key(argument: &Arg) -> String {
  argument.get_long().unwrap_or_else(|| argument.get_id().as_str()).to_string()
}

#[derive(Clone, Debug)]
pub struct CommandGroup {
  pub name: &'static str,
  pub heading: &'static str,
  pub children: Vec<CommandNode>,
}

impl CommandGroup {
  pub fn new(name: &'static str, heading: &'static str) -> Self {
    Self {
      name,
      heading,
      children: Vec::new(),
    }
  }

  pub fn command(mut self, command: InvokeCommand) -> Self {
    self.children.push(CommandNode::Command(command));
    self
  }

  pub fn group(mut self, group: CommandGroup) -> Self {
    self.children.push(CommandNode::Group(group));
    self
  }
}

#[derive(Clone, Debug)]
pub enum CommandNode {
  Command(InvokeCommand),
  Group(CommandGroup),
}

/// Build one handler-first invoke command from command-local clap arguments.
#[doc(hidden)]
pub fn typed_spec<T>(
  id: &'static str,
  namespace: InvokeNamespace,
  description: &'static str,
  support: CommandSupport,
  runner: RunnerSupport,
  handler: InvokeCommandHandler,
) -> InvokeCommand
where
  T: clap::Args + FromArgMatches + Clone + Serialize + DeserializeOwned + Send + Sync + 'static,
{
  InvokeCommand {
    id,
    namespace,
    description,
    target: TargetPolicy::default(),
    support,
    runner,
    role: CommandRole::Desktop,
    typed_command: typed_command::<T>,
    typed_parse: parse_cli_args::<T>,
    handler,
  }
}

#[doc(hidden)]
pub fn decode_args<T>(input: &InvokeCommandInput) -> Result<T, String>
where
  T: clap::Args + Clone + DeserializeOwned + 'static,
{
  if let Some(args) = input.typed_args.as_ref().and_then(TypedInvokeArgs::get::<T>) {
    return Ok(args.clone());
  }
  // Keys are the declared long names; `InvokeCommand::validate` rejects any other
  // spelling before a handler decodes them.
  let protocol_inputs = &input.inputs;
  let values = protocol_inputs.iter().map(|(name, value)| (name.as_str().into_deserializer(), ProtocolValue(value)));
  T::deserialize(MapDeserializer::<_, serde::de::value::Error>::new(values)).map_err(|error| error.to_string())
}

#[doc(hidden)]
pub fn encode_args<T: Serialize>(args: &T) -> Result<BTreeMap<String, String>, String> {
  let value = serde_json::to_value(args).map_err(|error| format!("failed to encode typed invoke arguments: {error}"))?;
  let object = value.as_object().ok_or_else(|| "typed invoke arguments must serialize as an object".to_string())?;
  let mut inputs = BTreeMap::new();
  for (name, value) in object {
    let text = match value {
      serde_json::Value::Null => continue,
      serde_json::Value::String(value) => value.clone(),
      serde_json::Value::Bool(value) => value.to_string(),
      serde_json::Value::Number(value) => value.to_string(),
      other => serde_json::to_string(other).map_err(|error| format!("failed to encode invoke argument {name}: {error}"))?,
    };
    inputs.insert(name.clone(), text);
  }
  Ok(inputs)
}

#[doc(hidden)]
pub fn deserialize_optional_nonzero_u8<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
  D: serde::Deserializer<'de>,
{
  let value = <Option<u8> as serde::Deserialize>::deserialize(deserializer)?;
  match value {
    Some(0) => Err(serde::de::Error::custom("expected an integer within 1..=255")),
    value => Ok(value),
  }
}

/// Deserializes one protocol string directly into the field type requested by
/// the command input. This keeps MCP decoding independent from CLI argv while
/// preserving the existing string-valued invoke protocol.
struct ProtocolValue<'a>(&'a str);

impl<'de> IntoDeserializer<'de, serde::de::value::Error> for ProtocolValue<'de> {
  type Deserializer = Self;

  fn into_deserializer(self) -> Self::Deserializer {
    self
  }
}

macro_rules! deserialize_number {
  ($method:ident, $visit:ident, $ty:ty) => {
    fn $method<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
      V: Visitor<'de>,
    {
      let value = self.0.parse::<$ty>().map_err(serde::de::Error::custom)?;
      visitor.$visit(value)
    }
  };
}

impl<'de> serde::Deserializer<'de> for ProtocolValue<'de> {
  type Error = serde::de::value::Error;

  fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
  where
    V: Visitor<'de>,
  {
    visitor.visit_borrowed_str(self.0)
  }

  fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value, Self::Error>
  where
    V: Visitor<'de>,
  {
    visitor.visit_bool(self.0.parse::<bool>().map_err(serde::de::Error::custom)?)
  }

  deserialize_number!(deserialize_i8, visit_i8, i8);
  deserialize_number!(deserialize_i16, visit_i16, i16);
  deserialize_number!(deserialize_i32, visit_i32, i32);
  deserialize_number!(deserialize_i64, visit_i64, i64);
  deserialize_number!(deserialize_i128, visit_i128, i128);
  deserialize_number!(deserialize_u8, visit_u8, u8);
  deserialize_number!(deserialize_u16, visit_u16, u16);
  deserialize_number!(deserialize_u32, visit_u32, u32);
  deserialize_number!(deserialize_u64, visit_u64, u64);
  deserialize_number!(deserialize_u128, visit_u128, u128);
  deserialize_number!(deserialize_f32, visit_f32, f32);
  deserialize_number!(deserialize_f64, visit_f64, f64);

  fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
  where
    V: Visitor<'de>,
  {
    visitor.visit_some(self)
  }

  fn deserialize_enum<V>(self, name: &'static str, variants: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error>
  where
    V: Visitor<'de>,
  {
    self.0.into_deserializer().deserialize_enum(name, variants, visitor)
  }

  // Repeated CLI arguments are JSON arrays in the string-valued invoke wire
  // format. Only sequence fields decode JSON; numeric-looking text stays text.
  fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, Self::Error>
  where
    V: Visitor<'de>,
  {
    let value: serde_json::Value = serde_json::from_str(self.0).map_err(serde::de::Error::custom)?;
    value.deserialize_seq(visitor).map_err(serde::de::Error::custom)
  }

  serde::forward_to_deserialize_any! {
    char str string bytes byte_buf unit unit_struct newtype_struct tuple
    tuple_struct map struct identifier ignored_any
  }
}

fn typed_command<T>(id: &'static str, description: &'static str) -> Command
where
  T: clap::Args,
{
  T::augment_args(Command::new(id).bin_name(format!("auv invoke {id}")).about(description))
}

fn parse_cli_args<T>(
  id: &'static str,
  description: &'static str,
  target: TargetPolicy,
  arguments: &[String],
) -> Result<InvokeCommandCliParse, String>
where
  T: clap::Args + FromArgMatches + Clone + Serialize + Send + Sync + 'static,
{
  let mut command = with_invoke_context(typed_command::<T>(id, description), target);
  let mut argv = Vec::with_capacity(arguments.len() + 1);
  argv.push(id.to_string());
  argv.extend(arguments.iter().cloned());
  let matches = match command.try_get_matches_from_mut(argv) {
    Ok(matches) => matches,
    Err(error) if error.kind() == ErrorKind::DisplayHelp => return Ok(InvokeCommandCliParse::Help),
    Err(error) => return Err(error.to_string()),
  };
  let args = T::from_arg_matches(&matches).map_err(|error| error.to_string())?;
  let inputs = encode_args(&args).map_err(|error| format!("failed to encode parsed {id} arguments: {error}"))?;
  Ok(InvokeCommandCliParse::Invoke {
    target: matches.get_one::<String>("auv_target").map(|value| crate::ExecutionTarget::parse(value)).transpose()?,
    inputs,
    typed_args: TypedInvokeArgs::new(args),
    store_root: matches.get_one::<PathBuf>("auv_store_root").cloned(),
    dry_run: matches.get_flag("auv_dry_run"),
    json: matches.get_flag("auv_json"),
    detail: matches.get_flag("auv_detail"),
    wide: matches.get_flag("auv_wide"),
    overlay_enabled: !matches.get_flag("auv_no_overlay"),
  })
}

pub(crate) fn with_invoke_context(command: Command, target: TargetPolicy) -> Command {
  let command = if target == TargetPolicy::Forbidden {
    let about = command.get_long_about().or_else(|| command.get_about()).map(ToString::to_string).unwrap_or_default();
    command.long_about(format!("{about}\n\n{}", target.help()))
  } else {
    command
  };
  command
    .arg(Arg::new("auv_target").long("target").value_name("TARGET").help(target.help()).hide(target == TargetPolicy::Forbidden))
    .arg(Arg::new("auv_dry_run").long("dry-run").action(ArgAction::SetTrue).help("Validate the operation without performing it."))
    .arg(Arg::new("auv_no_overlay").long("no-overlay").action(ArgAction::SetTrue).help("Disable live visual overlay presentation."))
    .arg(
      Arg::new("auv_store_root")
        .long("store-root")
        .value_name("PATH")
        .value_parser(clap::value_parser!(PathBuf))
        .help("Directory used to persist the recorded run and artifacts."),
    )
    .arg(Arg::new("auv_json").long("json").action(ArgAction::SetTrue).help("Render machine-readable JSON output."))
    .arg(Arg::new("auv_detail").long("detail").action(ArgAction::SetTrue).help("Include diagnostic detail in human output."))
    .arg(Arg::new("auv_wide").long("wide").action(ArgAction::SetTrue).help("Include extra columns in human table output."))
}

#[cfg(test)]
#[path = "command_test.rs"]
mod tests;
