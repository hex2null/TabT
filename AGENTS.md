# Repository Guidelines

## Project Structure and Module Organization

TabT is a native macOS terminal built as a Rust workspace. Keep dependencies flowing from `tabt-app` to `tabt-core`.

- `tabt-core/src/lib.rs` contains the dependency-free VT/ANSI parser, screen grid, scrollback and unit tests.
- `tabt-app/src/` contains the AppKit controller (`app.rs`), terminal renderer (`view.rs`), PTY handling (`pty.rs`) and Workbench features (`app/workbench/`). Register new Objective-C sources in `tabt-app/build.rs`.
- `bundle/` holds icons, themes, the plist template and packaging scripts. Build output goes to `target/` and `dist/`.

## Build, Test, and Development Commands

Run these commands from the workspace root with Rust and Xcode Command Line Tools installed.

- `make` builds and signs `dist/TabT Dev.app`.
- `make run` builds and launches a new development instance. Use the bundle for keyboard focus and menu testing.
- `make test` runs both crates’ tests on macOS.
- `make echo` exercises PTY input and resizing in a real terminal.
- `make dmg` packages the release app as `dist/TabT-<version>.dmg`.

Development uses `~/.tabt-dev`. Release builds use `~/.tabt`. Keep personal settings and terminal output out of commits.

## Coding Style and Naming

Use English for interface text, documentation, comments and agent instructions. Preserve Unicode input and rendering. Use four spaces, Rust `snake_case` functions and modules, `UpperCamelCase` types and `SCREAMING_SNAKE_CASE` constants. Use rustfmt on touched code and avoid unrelated formatting changes. Keep AppKit operations on the main thread. Validate input carefully because release builds abort on panic.

## Testing Guidelines

Add Rust `#[test]` cases beside the affected logic in a `#[cfg(test)]` module. Name tests after observable behavior. Run `cargo test -p tabt-core print_and_wrap` for a focused cross-platform example. Check UI changes in the development bundle, including keyboard navigation and narrow windows.

## Commits and Pull Requests

Follow the short imperative subjects in Git history, such as “Center wide glyphs in their two-column slot”. Keep version bumps separate where practical. Describe the behavior change, link relevant issues, list verification commands and attach screenshots for visible changes.
