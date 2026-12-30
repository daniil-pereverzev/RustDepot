//! Integration tests for the long-polling driver (`src/bot/polling.rs`):
//! strict RetryAfter compliance, bounded exponential backoff, request rate
//! limiting and update dispatch — all verified against a local mock Telegram
//! API (wiremock). These are integration tests with a mocked HTTP transport,
//! not live API tests.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Answers matched requests with a fixed template while recording the
/// arrival time of each request.
struct Recorder {
    times: Arc<Mutex<Vec<Instant>>>,
    template: ResponseTemplate,
}

impl Respond for Recorder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.times.lock().unwrap().push(Instant::now());
        self.template.clone()
    }
}

fn get_updates_path() -> String {
    format!("/bot{TEST_TOKEN}/getUpdates")
}

fn rate_limited(seconds: i64) -> ResponseTemplate {
    ResponseTemplate::new(429).set_body_json(serde_json::json!({
        "ok": false,
        "error_code": 429,
        "description": "Too Many Requests",
        "parameters": {"retry_after": seconds},
    }))
}

fn empty_updates() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "ok": true,
        "result": [],
    }))
}

fn server_error() -> ResponseTemplate {
    ResponseTemplate::new(500).set_body_json(serde_json::json!({
        "ok": false,
        "error_code": 500,
        "description": "Internal Server Error",
    }))
}

async fn mount_get_updates(
    mock: &MockServer,
    times: Arc<Mutex<Vec<Instant>>>,
    template: ResponseTemplate,
    up_to_n_times: Option<u64>,
) {
    let mock_builder = Mock::given(method("POST"))
        .and(path(get_updates_path()))
        .respond_with(Recorder { times, template });
    match up_to_n_times {
        Some(n) => mock_builder.up_to_n_times(n).mount(mock).await,
        None => mock_builder.mount(mock).await,
    }
}

/// Extract a multipart/form-data field value (telers always sends
/// multipart, even without files).
fn multipart_field<'a>(body: &'a str, field: &str) -> Option<&'a str> {
    let marker = format!("name=\"{field}\"");
    let after_marker = &body[body.find(&marker)? + marker.len()..];
    let after_header = &after_marker[after_marker.find("\r\n\r\n")? + 4..];
    let end = after_header.find("\r\n")?;
    Some(&after_header[..end])
}

/// Wait until `cond` holds or the timeout elapses; returns whether it held.
async fn wait_until(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    cond()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_after_is_waited_in_full_before_the_next_getupdates() {
    let t = setup_bot().await;
    t.mock_common().await;
    let times = Arc::new(Mutex::new(Vec::new()));

    // The first poll is rate limited for 1s; later polls return no updates.
    mount_get_updates(&t.mock, times.clone(), rate_limited(1), Some(1)).await;
    mount_get_updates(&t.mock, times.clone(), empty_updates(), None).await;

    let handle = tokio::spawn(rustdepot::bot::polling::run(t.dispatcher(), t.bot.clone()));

    let arrived = wait_until(|| times.lock().unwrap().len() >= 3, Duration::from_secs(15)).await;
    handle.abort();
    assert!(arrived, "at least three polls arrived");

    let times = times.lock().unwrap();
    assert!(times.len() >= 3);
    for pair in times.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= Duration::from_millis(900),
            "every retry waits the FULL retry_after (1s), gap {gap:?}"
        );
    }
    let total = times[times.len() - 1].duration_since(times[0]);
    assert!(
        total >= Duration::from_secs(2),
        "polls are spaced out, never a burst; total {total:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_rate_limit_does_not_avalanche() {
    let t = setup_bot().await;
    let times = Arc::new(Mutex::new(Vec::new()));
    mount_get_updates(&t.mock, times.clone(), rate_limited(1), None).await;

    let handle = tokio::spawn(rustdepot::bot::polling::run(t.dispatcher(), t.bot.clone()));
    tokio::time::sleep(Duration::from_millis(3500)).await;
    handle.abort();

    let times = times.lock().unwrap();
    assert!(times.len() >= 2, "retries do happen");
    assert!(
        times.len() <= 5,
        "1 initial + a few spaced retries in 3.5s, never an avalanche; got {}",
        times.len()
    );
    for pair in times.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= Duration::from_millis(900),
            "each retry waits the full retry_after, gap {gap:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_errors_back_off_exponentially() {
    let t = setup_bot().await;
    let times = Arc::new(Mutex::new(Vec::new()));
    mount_get_updates(&t.mock, times.clone(), server_error(), None).await;

    let handle = tokio::spawn(rustdepot::bot::polling::run(t.dispatcher(), t.bot.clone()));
    let arrived = wait_until(|| times.lock().unwrap().len() >= 3, Duration::from_secs(20)).await;
    handle.abort();
    assert!(arrived, "three attempts arrived");

    let times = times.lock().unwrap();
    let gap1 = times[1].duration_since(times[0]);
    let gap2 = times[2].duration_since(times[1]);
    assert!(
        gap1 >= Duration::from_millis(800),
        "first backoff ~1s, got {gap1:?}"
    );
    assert!(
        gap2 >= Duration::from_millis(1600),
        "second backoff ~2s (exponential growth), got {gap2:?}"
    );
    assert!(
        gap2 < Duration::from_secs(10),
        "backoff stays bounded, got {gap2:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instant_empty_answers_never_spin_the_loop() {
    let t = setup_bot().await;
    let times = Arc::new(Mutex::new(Vec::new()));
    // The mock answers instantly with no updates — a real Telegram would
    // hold the long poll for 30s. The driver must still pace itself.
    mount_get_updates(&t.mock, times.clone(), empty_updates(), None).await;

    let handle = tokio::spawn(rustdepot::bot::polling::run(t.dispatcher(), t.bot.clone()));
    tokio::time::sleep(Duration::from_millis(3500)).await;
    handle.abort();

    let times = times.lock().unwrap();
    assert!(
        times.len() <= 5,
        "request rate is bounded to ~1/s even on instant answers; got {}",
        times.len()
    );
    assert!(times.len() >= 2, "polling continues");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polled_updates_are_dispatched_and_the_offset_advances() {
    let t = setup_bot().await;
    t.mock_common().await;
    let times = Arc::new(Mutex::new(Vec::new()));

    // One poll returns a /start update (update_id 1), later polls are empty.
    let update: serde_json::Value = serde_json::from_str(&text_update(USER_ID, "/start")).unwrap();
    mount_get_updates(
        &t.mock,
        times.clone(),
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "result": [update],
        })),
        Some(1),
    )
    .await;
    mount_get_updates(&t.mock, times.clone(), empty_updates(), None).await;

    let handle = tokio::spawn(rustdepot::bot::polling::run(t.dispatcher(), t.bot.clone()));

    // The update flows through the real router into the /start handler,
    // which answers with sendMessage on the mock.
    let start = Instant::now();
    let mut delivered = false;
    while start.elapsed() < Duration::from_secs(15) {
        if !t.bodies_for("sendMessage").await.is_empty() {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        delivered,
        "the polled update reached the /start handler (sendMessage was sent)"
    );

    // Wait for the following poll so the offset advancement is observable.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if t.bodies_for("getUpdates").await.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    handle.abort();

    // The offset advanced past the dispatched update (update_id 1 -> 2).
    let bodies = t.bodies_for("getUpdates").await;
    assert!(bodies.len() >= 2, "at least two polls happened");
    assert_eq!(
        multipart_field(&bodies[0], "offset"),
        None,
        "the first poll starts without an offset: {}",
        bodies[0]
    );
    assert_eq!(
        multipart_field(&bodies[1], "offset"),
        Some("2"),
        "the second poll confirms update_id 1 via offset 2: {}",
        bodies[1]
    );
}
