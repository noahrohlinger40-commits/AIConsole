# winget manifest for AIConsole

These three files are the package manifest, kept here so they can be reviewed. Nothing is
submitted from this repo: whoever publishes does these steps.

1. Build and publish a release with `aiconsole.exe` and `aiconsole.exe.sha256`.
2. In `NoahRohlinger.AIConsole.installer.yaml`, put the release's tag in `InstallerUrl` and its
   hash in `InstallerSha256`. Set `PackageVersion` to the same version in all three files
   (the test in tests/winget.rs checks they agree with Cargo.toml and with each other).
3. `winget validate --manifest packaging\winget`
4. `winget install --manifest packaging\winget` to try it (needs `winget settings --enable
   LocalManifestFiles`).
5. Open the pull request to microsoft/winget-pkgs with the three files under
   `manifests\n\NoahRohlinger\AIConsole\<version>\`.

The package is a `portable` install: winget puts aiconsole.exe on the PATH and removes it again.
Explorer's menu entries and the aiconsole:// links are separate: `aiconsole install` adds them,
`aiconsole uninstall` takes them away.
