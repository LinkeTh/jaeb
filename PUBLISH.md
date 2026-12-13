# Publishing a release

Maintainer checklist. Releases are prepared on a `release/vX.Y.Z` branch; `main` gets one squashed
`release: vX.Y.Z` commit per release, and that commit is tagged `vX.Y.Z`.

## 1. Prepare (on the release branch)

- Bump only the crates changed since their last release (`git diff --stat vLAST..HEAD -- <crate>`), and raise the
  internal dependency requirements on them to the new versions.
- Do not change or remove a `pub` item of `jaeb-macro-support` within a minor line: the published macro crates depend on
  it as `"0.x"` and resolve against every newer 0.x.y. Add a new function instead.
- `CHANGELOG.md`: rename `[Unreleased]` to `[X.Y.Z] - YYYY-MM-DD` and add an empty `[Unreleased]` above it.
- `README.md`: update the version in the install lines.
- Run the gate:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test
cargo doc --workspace --no-deps --all-features
RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib loom_tests
RUSTFLAGS="--cfg jaeb_loom" cargo test --release --lib --all-features loom_tests
# the public API snapshots must have no unreviewed diff (nightly pinned in CLAUDE.md)
cargo +nightly-2026-12-10 public-api -p jaeb --all-features -ss > public-api.txt
cargo +nightly-2026-12-10 public-api -p summer-jaeb --all-features -ss > public-api-summer-jaeb.txt
git diff --exit-code public-api.txt public-api-summer-jaeb.txt
# packages and verifies the bumped crates together, resolving their new versions locally
cargo package -p <crate> -p <crate> ...
```

## 2. Publish to crates.io

Publish dependencies before the crates that depend on them, and skip any crate that is not bumped:

1. `jaeb-macro-support`
2. `jaeb-macros`, `summer-jaeb-macros`
3. `jaeb-persistence` (before `jaeb`: `jaeb` depends on it, and its dev-dependency on `jaeb` is path-only)
4. `jaeb`
5. `summer-jaeb`

```sh
cargo login                  # once per machine
cargo publish -p <crate>     # in the order above; each one must be on crates.io before the next is published
```

A published version cannot be overwritten. To withdraw a broken one, run `cargo yank --version X.Y.Z <crate>`.

## 3. Merge, tag and push

```sh
git checkout main
git merge --squash release/vX.Y.Z
git commit -m "release: vX.Y.Z"
git tag vX.Y.Z
git push origin main vX.Y.Z
git branch -D release/vX.Y.Z        # -D: a squash merge does not count as merged
```
