//! Whether the transport serves a session's requests, and the wait for
//! it to serve again.
//!
//! `is_serving()` answers what `Session::request` checks, and
//! `wait_until_serving()` ends at each publication that makes the
//! transport serve: a cold start, a lazy 0→1 and a recovery
//! ([§ The device side](../../../docs/crates/rusty-photon-shared-transport.md#the-device-side)).
//! Each wait test holds the transport out of service until it lets the
//! publication happen, and watches a window first, so a wait that ends
//! early fails and one that misses the publication times out.

// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools
)]

mod common;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use common::{build_with_hooks, CountingHooks, EchoCodec};
use rusty_photon_shared_transport::SharedTransport;
use tokio::task::JoinHandle;

/// A task waiting for `st` to serve.
fn wait_for_serving(st: &Arc<SharedTransport<EchoCodec>>) -> JoinHandle<()> {
    let st = Arc::clone(st);
    tokio::spawn(async move { st.wait_until_serving().await })
}

/// Over a window, the wait must not end. It also lets the waiter reach
/// its wait before the test lets the publication happen.
async fn assert_still_waiting(waiter: &JoinHandle<()>) {
    for _ in 0..20 {
        assert!(
            !waiter.is_finished(),
            "the wait ended on a transport that does not serve"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The wait must end once the transport serves.
async fn assert_wait_ends(waiter: JoinHandle<()>, publication: &str) {
    let ended = tokio::time::timeout(Duration::from_secs(10), waiter).await;
    assert!(
        matches!(ended, Ok(Ok(()))),
        "{publication} never ended the wait: {ended:?}"
    );
}

#[tokio::test]
async fn the_transport_serves_from_its_start_until_a_reconnect_and_again_after_it() {
    let (st, cfg) = build_with_hooks(CountingHooks::default().hooks());
    assert!(!st.is_serving(), "nothing has been opened");

    st.start().await.unwrap();
    assert!(st.is_serving());
    let session = st.acquire().await.unwrap();
    session.request(b"ping".to_vec()).await.unwrap();

    cfg.set_fail(true);
    let _ = st.reconnect_now().await;
    assert!(
        !st.is_serving(),
        "a failed reconnect leaves it reconnecting"
    );
    assert!(
        session.request(b"ping".to_vec()).await.is_err(),
        "and the request gate agrees"
    );

    cfg.set_fail(false);
    st.reconnect_now().await.unwrap();
    assert!(st.is_serving());
    session.request(b"ping".to_vec()).await.unwrap();

    session.close().await.unwrap();
    st.shutdown().await.unwrap();
    assert!(!st.is_serving(), "a shut-down transport does not serve");
}

#[tokio::test]
async fn a_wait_on_a_serving_transport_ends_at_once() {
    let (st, _cfg) = build_with_hooks(CountingHooks::default().hooks());
    st.start().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), st.wait_until_serving())
        .await
        .expect("a serving transport kept the wait waiting");
    st.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_wait_ends_at_the_cold_start() {
    let (st, _cfg) = build_with_hooks(CountingHooks::default().hooks());
    let waiter = wait_for_serving(&st);
    assert_still_waiting(&waiter).await;
    st.start().await.unwrap();
    assert_wait_ends(waiter, "the cold start").await;
    st.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_wait_ends_at_the_lazy_open() {
    let (st, _cfg) = build_with_hooks(CountingHooks::default().hooks());
    let waiter = wait_for_serving(&st);
    assert_still_waiting(&waiter).await;
    let session = st.acquire().await.unwrap();
    assert_wait_ends(waiter, "the lazy open").await;
    session.close().await.unwrap();
}

/// The supervisor's recovery, woken by a request that failed on the
/// wire, as a driver's is.
#[tokio::test]
async fn a_wait_ends_when_the_supervisor_recovers_the_transport() {
    let (st, cfg) = build_with_hooks(CountingHooks::default().hooks());
    st.set_reconnect_interval(Duration::from_millis(50)).await;
    st.start().await.unwrap();
    let session = st.acquire().await.unwrap();

    // The port does not open again until the test lets it.
    cfg.set_fail(true);
    cfg.fail_recvs.store(true, Ordering::SeqCst);
    assert!(session.request(b"ping".to_vec()).await.is_err());
    let waiter = wait_for_serving(&st);
    assert_still_waiting(&waiter).await;
    assert!(
        st.is_reconnecting(),
        "precondition: the supervisor took up the lost link"
    );

    cfg.set_fail(false);
    assert_wait_ends(waiter, "the recovery").await;
    assert!(st.is_serving());
    session.request(b"ping".to_vec()).await.unwrap();

    session.close().await.unwrap();
    st.shutdown().await.unwrap();
}
