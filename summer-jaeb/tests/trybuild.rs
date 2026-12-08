//! Compile-fail tests for the `#[event_listener]` proc macro.
//!
//! These tests verify that incorrect usage produces clear, actionable
//! compiler diagnostics rather than cryptic errors from generated code.

#[test]
fn compile_fail() {
    // Snapshots are recorded with one pinned rustc; CI runs them only in that job.
    if std::env::var_os("JAEB_SKIP_TRYBUILD").is_some() {
        return;
    }
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile_fail/*.rs");
    t.pass("tests/pass/*.rs");
}
