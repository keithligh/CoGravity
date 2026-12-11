# Windows GitHub CLI Bridge (Optional Antigravity 2.0 Plugin)

Optional local Antigravity 2.0 plugin bundled with [CoGravity](../../README.md) that prevents false `"The token in keyring is invalid"` stops on Windows across your Primary Antigravity 2.0 installation and all shared CoGravity Spaces.

## Why This Happens on Windows

CoGravity preserves your host `APPDATA`, `.gitconfig` (`GIT_CONFIG_GLOBAL`), and Windows Credential Manager entries (`git:https://github.com` and `gh:github.com:<user>`), so your `git` and `gh` sign-ins are shared across Spaces.

However, inside Antigravity 2.0's Windows agent command runner, HTTPS requests pass through a local proxy whose CA certificate is passed via `SSL_CERT_FILE`, `GIT_SSL_CAINFO`, and `CURL_CA_BUNDLE`:

- `git` honors `GIT_SSL_CAINFO` and authenticates via Git Credential Manager (`git push`, `git pull`, `git fetch`, and `git ls-remote` work natively).
- `gh.exe` (Go on Windows) ignores `SSL_CERT_FILE` and fails TLS with `x509: certificate signed by unknown authority`, which `gh auth status` misleadingly prints as `"The token in keyring is invalid."`
- Windows Schannel `curl.exe` (`System32` and `Git\mingw64\bin`) fails with `exit 60 (SEC_E_UNTRUSTED_ROOT)`.
- `gh auth token` reads your valid Windows Credential Manager token locally with zero network call, and Windows PowerShell `Invoke-RestMethod` / `Invoke-WebRequest -UseBasicParsing` authenticates cleanly against `https://api.github.com`.

## 1-Step Installation

Run this idempotent PowerShell snippet from the CoGravity repository root once to install or update the plugin inside your global Antigravity plugins directory:

```powershell
$dest = "$env:USERPROFILE\.gemini\config\plugins\windows-github-bridge"
New-Item -ItemType Directory -Force -Path $dest | Out-Null
Copy-Item -Path 'extras\windows-github-bridge\*' -Destination $dest -Recurse -Force
```

Antigravity 2.0 discovers and enables plugins under `%USERPROFILE%\.gemini\config\plugins\` automatically from the next turn (no restart required). Every CoGravity Space with **Share my installed skills, plugins & presets** enabled links `%USERPROFILE%\.gemini\config\plugins` via a live NTFS junction (if a Space was created before that folder existed on your host, it picks up the junction automatically on its next launch).
