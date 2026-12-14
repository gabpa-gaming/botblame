use zed_extension_api as zed;

/// Starts `botblame lsp` for the configured languages. The binary must be on
/// the PATH of the worktree (`cargo install --path .`).
struct BotblameExtension;

impl zed::Extension for BotblameExtension {
    fn new() -> Self {
        BotblameExtension
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &zed::LanguageServerId,
        worktree: &zed::Worktree,
    ) -> zed::Result<zed::Command> {
        let command = worktree.which("botblame").ok_or_else(|| {
            "botblame was not found on PATH; install it with `cargo install --path .`".to_string()
        })?;
        Ok(zed::Command {
            command,
            args: vec!["lsp".to_string()],
            env: Default::default(),
        })
    }
}

zed::register_extension!(BotblameExtension);
