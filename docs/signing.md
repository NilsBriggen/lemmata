# Signing and notarization for v5.0

Status: **not active.** Every release so far ships unsigned: the Mac app and command-line tool
carry an ad hoc signature (`codesign --sign -`, which Apple silicon needs to run code at all),
and the Windows installers carry none. Users see Gatekeeper's "cannot be opened" dialog and
SmartScreen's "Windows protected your PC". This document is the complete list of what has to
exist, and the exact edits to make, so that signing for v5.0 is an afternoon of pasting once the
certificates exist, not a research project.

**The snippets below have not run yet**: there are no certificates to run them with. They are
written against the current `release.yml`, `package-app.sh` and `package-cli.sh`, but the first
signed beta (a `-beta.N` tag, before v5.0) is their test; do not make v5.0 itself the first
signed build.

Nothing here changes a build until its secrets are set. Every step below is gated on a secret
being present, the same way `LEMMATA_SYMBOLS_TOKEN` gates the symbol upload today: with no
signing secrets, the release builds exactly as it does now. (One deliberate exception, in step 1:
once the edits are in, a plain v5+ release refuses to publish unsigned.)

Two things are already signed and are **not** what this document is about:

- The updater signature (minisign, `TAURI_SIGNING_PRIVATE_KEY`): it proves a download came from
  us to the app's own updater. It stays as it is. Its one constraint on everything below:
  **minisign signs last.** Authenticode rewrites the `.exe`, and stapling rewrites the `.app`, so
  any file the updater downloads must be platform-signed (and notarized, and stapled) before
  `cargo packager signer sign` runs at the end of `scripts/package-app.sh`, or the updater's
  check fails for every user. `release.yml`'s "Check the updater manifest" step catches that
  before publishing, so the failure mode is a failed release, not broken clients.
- The ad hoc signature on macOS. It is replaced by the Developer ID signature, never added to it.

## What Nils has to provide

### Apple (Developer ID + notarization)

1. **Apple Developer Program membership** (individual is fine; 99 USD/year). The team ID is the
   10-character code on developer.apple.com → Membership.
2. **A "Developer ID Application" certificate** (not "Apple Development", not "Apple
   Distribution": those are for the App Store and are rejected by Gatekeeper outside it).
   Create it in Xcode → Settings → Accounts → Manage Certificates, or with a CSR from Keychain
   Access. Export it **with its private key** as a `.p12` with a strong password.
3. **An App Store Connect API key for notarization** (App Store Connect → Users and Access →
   Integrations → Team Keys, role *Developer*). Download the `.p8` (only possible once), and
   note its Key ID and the Issuer ID shown above the key list. This is preferred over an Apple
   ID + app-specific password: it is not tied to a person's login and can be revoked alone.

### Windows (Authenticode)

Since June 2023, publicly trusted code-signing keys must live in a hardware security module.
There is no more "download a `.pfx` and put it in a secret". The practical options for CI:

| Option | What CI needs | Notes |
|---|---|---|
| **Azure Artifact Signing** (formerly Trusted Signing) | An Azure subscription, a signing account + certificate profile, a service principal (or OIDC federation) with the *Artifact Signing Certificate Profile Signer* role | Cheapest (around 10 USD/month), signtool plugin, no token to ship. **Check eligibility first**: Microsoft has limited it by country and by individual vs. organisation, and this has changed several times; a Swiss individual may or may not qualify. |
| **Cloud HSM from a CA** (SSL.com eSigner, DigiCert KeyLocker, Certum SimplySign) | The provider's CLI plus account credentials / TOTP secret as secrets | Works for individuals in Switzerland. OV certificate, roughly 130–400 USD/year. |
| A USB token (OV/EV) | Not usable from GitHub-hosted runners | Only with a self-hosted Windows runner. Not recommended. |

Whichever is chosen, it must end up as **one command that signs one file**, with `%1` (or `$1`)
for the path. Everything below is written against that, so swapping providers touches one line.

OV vs. EV: since 2024, EV no longer skips SmartScreen's reputation check either; both build
reputation over downloads. OV is enough.

## The secrets

Add these as **repository secrets** (Settings → Secrets and variables → Actions). If releases
should only be signable from a protected environment, create an environment `release` with a
required reviewer and put them there instead; then add `environment: release` to the `macos`,
`build` and `cli` jobs.

| Secret | Value | Used by |
|---|---|---|
| `APPLE_CERTIFICATE` | `base64 -i DeveloperID.p12` (one line) | `macos`, `cli` (macOS) |
| `APPLE_CERTIFICATE_PASSWORD` | the `.p12`'s export password | `macos`, `cli` (macOS) |
| `APPLE_SIGNING_IDENTITY` | `Developer ID Application: Nils Briggen (TEAMID1234)`, exactly as `security find-identity -v -p codesigning` prints it | `macos`, `cli` (macOS) |
| `APPLE_TEAM_ID` | the 10-character team ID | `macos`, `cli` (macOS) |
| `APPLE_API_KEY` | the API key's Key ID | `macos`, `cli` (macOS) |
| `APPLE_API_ISSUER` | the Issuer ID (a UUID) | `macos`, `cli` (macOS) |
| `APPLE_API_KEY_P8` | `base64 -i AuthKey_XXXX.p8` (one line) | `macos`, `cli` (macOS) |
| `WINDOWS_SIGN_*` | provider-specific, see below | `build` (Windows), `cli` (Windows) |

For Azure Artifact Signing, `WINDOWS_SIGN_*` is: `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`,
`AZURE_CLIENT_SECRET` (or none of the secret if OIDC federation is set up), plus the
**variables** (not secrets) `WINDOWS_SIGN_ENDPOINT` (e.g. `https://weu.codesigning.azure.net`),
`WINDOWS_SIGN_ACCOUNT` and `WINDOWS_SIGN_PROFILE`.

## Edits, in order

### 1. `release.yml` → `verify`: refuse a half-configured release

A release where only some of the signing secrets are set would publish a mix of signed and
unsigned files. Add to the "Check the publishing secrets and the release notes" step's `env:`

```yaml
          APPLE_CERTIFICATE: ${{ secrets.APPLE_CERTIFICATE }}
          APPLE_CERTIFICATE_PASSWORD: ${{ secrets.APPLE_CERTIFICATE_PASSWORD }}
          APPLE_SIGNING_IDENTITY: ${{ secrets.APPLE_SIGNING_IDENTITY }}
          APPLE_TEAM_ID: ${{ secrets.APPLE_TEAM_ID }}
          APPLE_API_KEY: ${{ secrets.APPLE_API_KEY }}
          APPLE_API_ISSUER: ${{ secrets.APPLE_API_ISSUER }}
          APPLE_API_KEY_P8: ${{ secrets.APPLE_API_KEY_P8 }}
```

and to its script, before the notes check:

```bash
          # Signing is all or nothing: some of the Apple secrets is a mistake, not a choice.
          apple="APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_SIGNING_IDENTITY APPLE_TEAM_ID APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_P8"
          set_count=0; for name in $apple; do [[ -n "${!name}" ]] && set_count=$((set_count + 1)); done
          if (( set_count != 0 && set_count != 7 )); then
            echo "::error::Only $set_count of the 7 Apple signing secrets are set; set all or none."; exit 1
          fi
          # From v5.0 on a plain release must be signed; betas may still go out unsigned.
          if [[ "$GITHUB_REF_NAME" != *-* ]] && (( set_count == 0 )) && [[ "${GITHUB_REF_NAME#v}" != [0-4].* ]]; then
            echo "::error::A v5+ release must be signed: the Apple signing secrets are not set."; exit 1
          fi
```

(Do the same for the Windows secrets once the provider is chosen.)

### 2. macOS app: `release.yml` → `macos` job

Add one step **before** "Package" that puts the certificate in a throwaway keychain and the API
key in a file, and only does anything when the secret exists:

```yaml
      - name: Prepare signing (only with the Apple secrets)
        id: apple
        shell: bash
        env:
          APPLE_CERTIFICATE: ${{ secrets.APPLE_CERTIFICATE }}
          APPLE_CERTIFICATE_PASSWORD: ${{ secrets.APPLE_CERTIFICATE_PASSWORD }}
          APPLE_API_KEY_P8: ${{ secrets.APPLE_API_KEY_P8 }}
        run: |
          if [[ -z "$APPLE_CERTIFICATE" ]]; then echo "enabled=false" >> "$GITHUB_OUTPUT"; exit 0; fi
          kc="$RUNNER_TEMP/signing.keychain-db"; kcpw=$(openssl rand -hex 24)
          security create-keychain -p "$kcpw" "$kc"
          security set-keychain-settings -lut 3600 "$kc"
          security unlock-keychain -p "$kcpw" "$kc"
          echo "$APPLE_CERTIFICATE" | base64 --decode > "$RUNNER_TEMP/cert.p12"
          security import "$RUNNER_TEMP/cert.p12" -k "$kc" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
          rm "$RUNNER_TEMP/cert.p12"
          security set-key-partition-list -S apple-tool:,apple: -s -k "$kcpw" "$kc" >/dev/null
          security list-keychains -d user -s "$kc" $(security list-keychains -d user | tr -d '"')
          echo "$APPLE_API_KEY_P8" | base64 --decode > "$RUNNER_TEMP/AuthKey.p8"
          echo "enabled=true" >> "$GITHUB_OUTPUT"
```

and extend the "Package" step's `env:` (the variables stay empty without the secrets, which is
what keeps the unsigned path):

```yaml
          APPLE_SIGNING_IDENTITY: ${{ secrets.APPLE_SIGNING_IDENTITY }}
          APPLE_API_KEY: ${{ secrets.APPLE_API_KEY }}
          APPLE_API_ISSUER: ${{ secrets.APPLE_API_ISSUER }}
          APPLE_API_KEY_PATH: ${{ steps.apple.outputs.enabled == 'true' && format('{0}/AuthKey.p8', runner.temp) || '' }}
```

Add a last step `if: always() && steps.apple.outputs.enabled == 'true'` that runs
`security delete-keychain "$RUNNER_TEMP/signing.keychain-db"; rm -f "$RUNNER_TEMP/AuthKey.p8"`.
Hosted runners are discarded after the job, but the cleanup is cheap and correct on a
self-hosted one.

Do **not** set `signing-identity` in `[package.metadata.packager.macos]` (apps/lemmata/Cargo.toml).
cargo-packager would then sign and notarize its own universal `.app` and `.dmg`, but
`package-app.sh` afterwards swaps the program inside each per-architecture copy and builds the
per-architecture DMGs itself with `hdiutil`. Each swap breaks the bundle's seal. The signing has
to happen in `package-app.sh`, after the swap, which is also the only place that knows which files
ship.

### 3. macOS app: `scripts/package-app.sh`

Replace the ad hoc signatures with a helper that signs with the Developer ID when
`APPLE_SIGNING_IDENTITY` is set and falls back to today's ad hoc signature otherwise:

```bash
# Developer ID with the hardened runtime and a secure timestamp when release.yml provides an
# identity (notarization requires both); the ad hoc signature Apple silicon needs otherwise.
mac_sign() {
  if [[ -n ${APPLE_SIGNING_IDENTITY:-} ]]; then
    codesign --force --options runtime --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$@"
  else
    codesign --force --sign - "$@"
  fi
}
# Submits one file (zip or dmg) and waits; fails the build if Apple rejects it, and prints
# Apple's log, which names the offending file.
notarize() {
  [[ -n ${APPLE_SIGNING_IDENTITY:-} ]] || return 0
  local out id
  out=$(xcrun notarytool submit "$1" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
        --issuer "$APPLE_API_ISSUER" --wait --timeout 30m --output-format json)
  echo "$out"
  id=$(plutil -extract id raw - <<<"$out")
  if [[ $(plutil -extract status raw - <<<"$out") != Accepted ]]; then
    xcrun notarytool log "$id" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER"
    exit 1
  fi
}
```

Then, in the existing flow:

1. `codesign --force --sign - "$bin/lemmata-app"` after `lipo` → `mac_sign "$bin/lemmata-app"`.
2. Run `cargo packager` with `app` only on macOS (drop `dmg` from `packager_formats` for
   `universal-apple-darwin`); the universal DMG is made with `hdiutil` below like the
   per-architecture ones, so every DMG holds a signed, stapled app.
3. Right after `app=$(find ...)`: `mac_sign "$app"` (signs the bundle, sealing the resources;
   no `--deep`, which Apple discourages).
4. In the per-architecture loop, after copying the thin program in:
   `mac_sign "$tmp/$(basename "$app")"` (the whole bundle, not only `$thin`: replacing the
   program broke the seal).
5. Notarize all three apps in **one** submission, then staple each, **before** the tarballs and
   DMGs are made (restructure the loop into: prepare the three app copies → sign → one
   `ditto -c -k --keepParent` zip of them → `notarize` → `xcrun stapler staple` each → tar and
   `hdiutil` each).
6. Each DMG: `mac_sign "$dmg"`, `notarize "$dmg"`, `xcrun stapler staple "$dmg"`. (A stapled
   app inside an unstapled DMG still opens online, but the DMG itself then warns offline.)
7. The minisign loop at the end stays last.

Hardened runtime check: the app runs `latexmk`, `git`, `tectonic` and `texlab` as child
processes and talks to Metal. None of that needs an entitlement. If a signed build fails at start
with a code-signing crash, the fix is an `entitlements.plist` passed as
`--entitlements` in `mac_sign`, not dropping `--options runtime` (notarization rejects that).

Verification, on the runner, after packaging (add as a step; it prints why a check fails):

```bash
codesign --verify --deep --strict --verbose=2 target/packager/*.app
spctl --assess --type execute --verbose target/packager/*.app
for d in target/packager/*.dmg; do spctl --assess --type open --context context:primary-signature --verbose "$d"; xcrun stapler validate "$d"; done
```

### 4. macOS command-line tool: `scripts/package-cli.sh` and the `cli` job

`package-cli.sh` signs the universal binary ad hoc (`codesign --force --sign - "$out/$exe"`).
With `APPLE_SIGNING_IDENTITY` set: `codesign --force --options runtime --timestamp --sign
"$APPLE_SIGNING_IDENTITY" "$out/$exe"`, then notarize a zip of the binary
(`ditto -c -k "$out/$exe" "$out.zip"` + `notarytool submit --wait`). A bare binary cannot be
stapled; Gatekeeper finds its ticket online. The `cli` job needs the same "Prepare signing" step
(macOS matrix entry only: `if: runner.os == 'macOS'`) and the same `env:` on "Build and pack".
CI's `test` job calls `package-cli.sh` without secrets and keeps the ad hoc path.

### 5. Windows app: `scripts/package-app.sh` + `release.yml` → `build` job

Do **not** put `certificate-thumbprint` or `sign-command` in
`[package.metadata.packager.windows]`: that config is read from Cargo.toml on every build, so it
would make unsigned builds (CI, forks, betas before the certificate exists) fail. Sign from the
script instead, gated on an environment variable, at three points:

```bash
# Authenticode with release.yml's signing command when it is set ("%1" is the file); nothing
# otherwise. Before minisign: Authenticode rewrites the file.
win_sign() {
  [[ -n ${WINDOWS_SIGN_COMMAND:-} ]] || return 0
  local f
  for f in "$@"; do
    local cmd=${WINDOWS_SIGN_COMMAND//\%1/\"$(cygpath -w "$f")\"}
    eval "$cmd"
  done
}
```

1. After `split-debuginfo.sh` and before `cargo packager`: `win_sign "$bin/$exe"`, so the program
   inside both installers is signed. (`cp "$bin/$exe" target/release/` follows, and copies the
   signed file.)
2. After `cargo packager`: `win_sign "$out"/*-setup.exe "$out"/*.msi`.
3. Then verify: `signtool verify /pa /v <file>` for each (signtool is on the Windows runner
   under `C:\Program Files (x86)\Windows Kits\10\bin\*\x64\`).

`WINDOWS_SIGN_COMMAND` comes from release.yml, so the provider is configured in exactly one place.
For Azure Artifact Signing, add before "Build and package" (Windows only):

```yaml
      - name: Prepare signing (Windows, only with the Azure secrets)
        if: runner.os == 'Windows'
        id: winsign
        shell: pwsh
        env:
          AZURE_CLIENT_ID: ${{ secrets.AZURE_CLIENT_ID }}
        run: |
          if (-not $env:AZURE_CLIENT_ID) { "enabled=false" >> $env:GITHUB_OUTPUT; exit 0 }
          nuget install Microsoft.ArtifactSigning.Client -OutputDirectory "$env:RUNNER_TEMP\as" -NonInteractive
          $dlib = (Get-ChildItem "$env:RUNNER_TEMP\as" -Recurse -Filter Azure.CodeSigning.Dlib.dll | Where-Object FullName -like '*x64*' | Select-Object -First 1).FullName
          @{ Endpoint = "${{ vars.WINDOWS_SIGN_ENDPOINT }}"; CodeSigningAccountName = "${{ vars.WINDOWS_SIGN_ACCOUNT }}"; CertificateProfileName = "${{ vars.WINDOWS_SIGN_PROFILE }}" } | ConvertTo-Json | Set-Content "$env:RUNNER_TEMP\as\metadata.json"
          $signtool = (Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter signtool.exe | Where-Object FullName -like '*x64*' | Sort-Object FullName -Descending | Select-Object -First 1).FullName
          "command=`"$signtool`" sign /v /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256 /dlib `"$dlib`" /dmdf `"$env:RUNNER_TEMP\as\metadata.json`" %1" >> $env:GITHUB_OUTPUT
          "enabled=true" >> $env:GITHUB_OUTPUT
```

and on "Build and package":

```yaml
          WINDOWS_SIGN_COMMAND: ${{ steps.winsign.outputs.command }}
          AZURE_TENANT_ID: ${{ secrets.AZURE_TENANT_ID }}
          AZURE_CLIENT_ID: ${{ secrets.AZURE_CLIENT_ID }}
          AZURE_CLIENT_SECRET: ${{ secrets.AZURE_CLIENT_SECRET }}
```

The NuGet package name and the DLL path have moved between releases of Microsoft's client
(it was `Microsoft.Trusted.Signing.Client` under the old product name); check the current names
when setting this up. For a CA cloud HSM, the step instead installs the CA's tool and sets
`command=` to its "sign one file" invocation; nothing else changes.

### 6. Windows command-line tool: `scripts/package-cli.sh`

After `cp "target/$target/release-cli/$exe" "$out/"` and before `7z`: the same `win_sign
"$out/$exe"` (copy the helper or move both helpers into a `scripts/sign.sh` that both scripts
source). The `cli` job's Windows entry needs the same "Prepare signing" step and `env:`.

### 7. After the first signed release

- `docs/release-checklist.md`: replace "the app opens from the DMG without a Gatekeeper dead end
  (right-click, Open, if it is ad hoc signed)" with "opens from the DMG with a plain double-click;
  `spctl -a -vv /Applications/Lemmata.app` says *Notarized Developer ID*", and add "the Windows
  installer's properties show a valid digital signature by Nils Briggen; SmartScreen names the
  publisher".
- README's install section: drop the "right-click, Open" and "More info → Run anyway" advice.
- The updater keeps working across the switch: it checks minisign, not the platform signature.
  But macOS ties some permissions (e.g. the Apple Events prompt) to the code signature, so the
  first signed version asks for them once more. Say so in that version's changelog.

## Cost of leaving it as is

Unsigned builds keep working; nothing in this document is needed for a build to succeed. The cost
is the first-run friction for every new user, and that macOS increasingly hides the bypass
(since macOS 15 the right-click → Open shortcut is gone; it is System Settings → Privacy &
Security → Open Anyway).
