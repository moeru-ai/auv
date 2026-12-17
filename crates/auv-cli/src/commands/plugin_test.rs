use clap::CommandFactory;

use super::*;

// ROOT CAUSE:
//
// New root commands were omitted from the plugin collision list, so plugins
// named auv-setup or auv-op were listed without a collision warning.
// Inspect the parsed command contract so future commands and aliases stay covered.
#[test]
fn builtin_commands_cover_the_root_command_tree() {
  let mut command = crate::cli::RootArgs::command();
  command.build();
  for subcommand in command.get_subcommands() {
    for name in std::iter::once(subcommand.get_name()).chain(subcommand.get_all_aliases()) {
      assert!(BUILTIN_COMMANDS.contains(&name), "missing built-in command: {name}");
    }
  }
}
