//! HTTP server exposing the feeds.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;

use crate::{
    feed::{Feed, Store},
    now,
};

pub fn router(store: Arc<Store>) -> Router {
    let limiter = Arc::new(RateLimiter::default());

    Router::new()
        .route("/", get(combined))
        .route("/trip-updates", get(async |State(store): SharedStore| protobuf(store.feed(now()))))
        .route("/trip-updates.json", get(async |State(store): SharedStore| Json(store.feed(now()))))
        // The SIRI API is not queried for vehicle positions: these feeds are always empty
        .route("/vehicle-positions", get(async || protobuf(Feed::empty(now()))))
        .route("/vehicle-positions.json", get(async || Json(Feed::empty(now()))))
        .with_state(store)
        .layer(middleware::from_fn_with_state(limiter, rate_limit))
}

type SharedStore = State<Arc<Store>>;

#[derive(Deserialize)]
struct CombinedQuery {
    format: Option<String>,
}

async fn combined(State(store): SharedStore, Query(query): Query<CombinedQuery>) -> Response {
    let feed = store.feed(now());
    if query.format.as_deref() == Some("json") { Json(feed).into_response() } else { protobuf(feed) }
}

fn protobuf(feed: Feed) -> Response {
    ([(header::CONTENT_TYPE, "application/x-protobuf")], feed.to_protobuf()).into_response()
}

// --- Rate limiting

const WINDOW: Duration = Duration::from_secs(5);
const LIMIT: u32 = 5;

/// Fixed-window limiter, by client, method and path.
#[derive(Default)]
struct RateLimiter {
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    /// Counts a hit; returns the hits in the current window and the time until it resets.
    fn hit(&self, key: String, now: Instant) -> (u32, Duration) {
        let mut windows = self.windows.lock().unwrap();
        windows.retain(|_, (started_at, _)| now.duration_since(*started_at) < WINDOW);
        let (started_at, hits) = windows.entry(key).or_insert((now, 0));
        *hits += 1;
        (*hits, WINDOW - now.duration_since(*started_at))
    }
}

async fn rate_limit(State(limiter): State<Arc<RateLimiter>>, request: Request, next: Next) -> Response {
    let client = request.headers().get("CF-Connecting-IP").and_then(|ip| ip.to_str().ok()).unwrap_or_default();
    let key = format!("{client}_{}_{}", request.method(), request.uri().path());
    let (hits, reset) = limiter.hit(key, Instant::now());
    let reset = HeaderValue::from(reset.as_secs_f64().ceil() as u64);

    let limited = hits > LIMIT;
    let mut response = if limited {
        let body = serde_json::json!({ "code": 429, "message": "Too many requests, please try again later." });
        (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response()
    } else {
        next.run(request).await
    };

    let headers = response.headers_mut();
    headers.insert("ratelimit-policy", HeaderValue::from_static("5;w=5"));
    headers.insert("ratelimit-limit", HeaderValue::from(LIMIT));
    headers.insert("ratelimit-remaining", HeaderValue::from(LIMIT.saturating_sub(hits)));
    headers.insert("ratelimit-reset", reset.clone());
    if limited {
        headers.insert(header::RETRY_AFTER, reset);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_resets_after_the_window() {
        let limiter = RateLimiter::default();
        let start = Instant::now();
        for hits in 1..=6 {
            assert_eq!(limiter.hit("a".into(), start).0, hits);
        }
        assert_eq!(limiter.hit("b".into(), start).0, 1);
        assert_eq!(limiter.hit("a".into(), start + WINDOW).0, 1);
    }
}
