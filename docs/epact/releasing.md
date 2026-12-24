# Releasing

Pushing a `epact-v<version>` tag builds, signs, and notarizes `Epact-aarch64.dmg`, publishes it as a GitHub release, and updates the cask in `timhagel/homebrew-tap`. Releases are Apple silicon only.

## Set up once

1. Create a public `timhagel/homebrew-tap` repository with at least one commit.
2. In your Apple Developer account, create a **Developer ID Application** certificate. Export it with its private key from Keychain Access as a password-protected `.p12`.
3. In App Store Connect, open **Users and Access → Integrations** and create a team API key with the **Developer** role. Apple only lets you download the `.p8` file once.
4. Create a fine-grained GitHub token with **Contents: Read and write** on `timhagel/homebrew-tap` only.
5. Add the repository secrets:

| Secret | Value |
| --- | --- |
| `MACOS_CERTIFICATE` | The `.p12`, base64-encoded |
| `MACOS_CERTIFICATE_PASSWORD` | The `.p12` password |
| `APPLE_NOTARIZATION_KEY` | Contents of the `.p8` file |
| `APPLE_NOTARIZATION_KEY_ID` | The API key's ID |
| `APPLE_NOTARIZATION_ISSUER_ID` | The issuer ID shown above the API keys |
| `HOMEBREW_TAP_TOKEN` | The GitHub token from step 4 |

`gh secret set` reads from stdin, so secret files don't need to be pasted:

```sh
base64 -i certificate.p12 | gh secret set MACOS_CERTIFICATE --repo timhagel/difft
gh secret set APPLE_NOTARIZATION_KEY --repo timhagel/difft < AuthKey.p8
```

To test the build and signing without publishing, run the **Epact Release** workflow manually. The DMG is attached to the run.

## Release

1. Set `version` in `crates/zed/Cargo.toml`, run `cargo check -p epact` to update `Cargo.lock`, and merge to `main`.
2. Tag the merged commit:

```sh
git tag epact-v0.1.0-alpha
git push origin epact-v0.1.0-alpha
```

Versions with a suffix such as `-alpha` are published as prereleases. Homebrew installs them like any other version.
