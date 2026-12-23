---
name: release
description: Preview release notes or publish a committed TabT version to GitHub.
---

# TabT releases

Run from the repository root. For a local installer, use `make dmg` and open
`dist/TabT-<version>.dmg`. This leaves Git history and remote releases unchanged.

## Prepare a release

1. Check the version in `tabt-app/Cargo.toml`, `Cargo.lock` and `bundle/Info.plist.in`.
   Update them together when a version bump is requested.
2. Run `make test`, exercise the development bundle and review `git status`.
3. Review the changes and commit before publishing. The release driver requires a clean tree.
4. With Node.js installed, preview the commits and generated notes.

```sh
node .claude/skills/release/driver.mjs preview
```

## Publish to GitHub

Only publish with explicit authorization. Confirm the target commit, origin remote,
GitHub CLI authentication and unused version tag. The following command creates
a local tag, pushes the tag to origin and creates a GitHub release.

```sh
node .claude/skills/release/driver.mjs create
```

The driver reads the app crate version. It leaves the branch, version files and DMG
assets untouched. Verify the remote release and any requested asset uploads separately.
If publication fails, check local and remote tags before retrying.
