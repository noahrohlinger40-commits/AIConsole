# AIConsole

AIConsole is a Windows app I've been building in Rust that lets you run a bunch of AI coding chats side by side, so you can see all of them at once instead of jumping between terminal tabs. Each chat is Claude Code or OpenAI's Codex running in its own hidden terminal. I got the idea from cmux, which only runs on Mac, and I'm also using this project to get more comfortable with Rust.

![A chat in AIConsole showing a colored code diff](docs/screenshot.png)

It's still a work in progress, but here's what works so far:

- Up to 8 chats in a grid that resizes to fit the window
- Picking a folder and a model for each new chat (Fable, Opus, Sonnet and Haiku for Claude, plus OpenAI's models through Codex)
- Checking if Claude Code and Codex are installed and signed in every time it opens, and graying out the ones that aren't, with a setup box that shows you what to type to connect them
- Full terminal colors, so code changes show up in red and green
- Session restore like cmux: the window, workspaces, splits, folders and shell scrollback come back on the next start, and Claude and Codex chats start again with `claude --resume <id>` or `codex resume <id>`. It is saved in `%APPDATA%\AIConsole\session.json`, and `config.json` with `{"terminal":{"autoResumeAgentSessions":false}}` turns the agent resume off

Next up is showing what each chat is doing in the sidebar (working, needs you, or done) using Claude Code's hooks, and then Windows notifications that take you to the right chat when you click them. I can't wait to keep building it!

## How it's built

The window is drawn with gpui, which is the UI framework from the Zed editor. The terminal engine is Ghostty's, through the ghostty-vt crate, and each chat runs in a Windows ConPTY through portable-pty.

## Building it

You'll need Windows, Rust with the MSVC toolchain, and Zig 0.17, since ghostty-vt builds Ghostty's engine from source. If Zig isn't on your PATH, just set the ZIG environment variable to your zig.exe.

```
cargo run --release
```

The folder list is saved in `%APPDATA%\AIConsole\folders.txt`, one folder per line. You can also add one right from the app with "Other folder…".
