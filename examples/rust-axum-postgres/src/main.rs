use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Item {
    sku: String,
    name: String,
    price_cents: i64,
}

#[derive(Debug, Deserialize)]
struct CreateItemRequest {
    sku: String,
    name: String,
    price_cents: i64,
}

#[derive(Clone)]
struct AppState {
    items: Arc<RwLock<Vec<Item>>>,
}

impl AppState {
    fn seeded() -> Self {
        Self {
            items: Arc::new(RwLock::new(vec![Item {
                sku: "SKU-001".to_string(),
                name: "Forgeway Mug".to_string(),
                price_cents: 1800,
            }])),
        }
    }
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "service": "rust-axum-postgres",
        "database_set": std::env::var("DATABASE_URL")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
    }))
}

async fn list_items(State(state): State<AppState>) -> Json<serde_json::Value> {
    let items = state.items.read().expect("items lock").clone();
    Json(serde_json::json!({ "items": items }))
}

async fn create_item(
    State(state): State<AppState>,
    Json(payload): Json<CreateItemRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    if payload.sku.trim().is_empty() || payload.name.trim().is_empty() || payload.price_cents <= 0 {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "sku, name, and positive price_cents are required"
            })),
        );
    }

    let item = Item {
        sku: payload.sku.trim().to_string(),
        name: payload.name.trim().to_string(),
        price_cents: payload.price_cents,
    };
    let mut items = state.items.write().expect("items lock");
    if items.iter().any(|existing| existing.sku == item.sku) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "item sku already exists"
            })),
        );
    }
    items.push(item.clone());
    (StatusCode::CREATED, Json(serde_json::json!({ "item": item })))
}

fn app_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/items", get(list_items).post(create_item))
        .with_state(state)
}

fn resolve_listen_addr(port: Option<&str>, addr: Option<&str>) -> String {
    if let Some(port) = port.map(str::trim).filter(|p| !p.is_empty()) {
        return format!("127.0.0.1:{port}");
    }
    if let Some(addr) = addr.map(str::trim).filter(|a| !a.is_empty()) {
        return addr.to_string();
    }
    "127.0.0.1:8080".to_string()
}

#[tokio::main]
async fn main() {
    let port = std::env::var("PORT").ok();
    let addr_env = std::env::var("ADDR").ok();
    let addr: SocketAddr = resolve_listen_addr(port.as_deref(), addr_env.as_deref())
        .parse()
        .expect("valid PORT or ADDR socket address");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind TCP listener");
    println!("rust-axum-postgres listening on http://{addr}");
    axum::serve(listener, app_router(AppState::seeded()))
        .await
        .expect("serve axum app");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct DatabaseUrlGuard(Option<std::ffi::OsString>);

    impl DatabaseUrlGuard {
        fn capture() -> Self {
            Self(std::env::var_os("DATABASE_URL"))
        }
    }

    impl Drop for DatabaseUrlGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(val) => std::env::set_var("DATABASE_URL", val),
                None => std::env::remove_var("DATABASE_URL"),
            }
        }
    }

    async fn fetch_healthz_json(app: &Router) -> serde_json::Value {
        let health = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        let bytes = health.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn healthz_and_items_enforce_positive_price_invariant() {
        let _guard = DatabaseUrlGuard::capture();
        let app = app_router(AppState::seeded());

        std::env::remove_var("DATABASE_URL");
        assert_eq!(fetch_healthz_json(&app).await["database_set"], false);

        std::env::set_var("DATABASE_URL", "");
        assert_eq!(fetch_healthz_json(&app).await["database_set"], false);

        std::env::set_var("DATABASE_URL", "   ");
        assert_eq!(fetch_healthz_json(&app).await["database_set"], false);

        std::env::set_var("DATABASE_URL", "postgres://localhost:5432/app");
        assert_eq!(fetch_healthz_json(&app).await["database_set"], true);

        let bad_item = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/items")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"sku":"SKU-BAD","name":"Zero","price_cents":0}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_item.status(), StatusCode::BAD_REQUEST);

        let good_item = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/items")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"sku":"SKU-002","name":"Sticker Pack","price_cents":500}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(good_item.status(), StatusCode::CREATED);

        let list = app
            .oneshot(
                Request::builder()
                    .uri("/items")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list.status(), StatusCode::OK);
        let bytes = list.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["items"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn resolve_listen_addr_prefers_port_then_addr_then_default() {
        assert_eq!(resolve_listen_addr(None, None), "127.0.0.1:8080");
        assert_eq!(resolve_listen_addr(Some(""), Some("")), "127.0.0.1:8080");
        assert_eq!(
            resolve_listen_addr(None, Some("0.0.0.0:9090")),
            "0.0.0.0:9090"
        );
        assert_eq!(
            resolve_listen_addr(Some("  "), Some("0.0.0.0:9090")),
            "0.0.0.0:9090"
        );
        assert_eq!(
            resolve_listen_addr(Some("4321"), Some("0.0.0.0:9090")),
            "127.0.0.1:4321"
        );
        assert_eq!(resolve_listen_addr(Some("3000"), None), "127.0.0.1:3000");
        assert!(resolve_listen_addr(Some("4321"), None)
            .parse::<SocketAddr>()
            .is_ok());
    }

    #[tokio::test]
    async fn create_item_rejects_duplicate_sku_with_conflict() {
        let app = app_router(AppState::seeded());

        // Seeded SKU-001 (with surrounding whitespace) must return 409 Conflict
        let dup_seeded = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/items")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"sku":"  SKU-001  ","name":"Duplicate Mug","price_cents":2000}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dup_seeded.status(), StatusCode::CONFLICT);

        // Fresh SKU succeeds, then repeating it returns 409 Conflict
        let created = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/items")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"sku":"SKU-009","name":"Notebook","price_cents":1200}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);

        let dup_new = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/items")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"sku":"SKU-009","name":"Notebook v2","price_cents":1500}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dup_new.status(), StatusCode::CONFLICT);

        let list = app
            .oneshot(
                Request::builder()
                    .uri("/items")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = list.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["items"].as_array().unwrap().len(), 2);
    }
}
