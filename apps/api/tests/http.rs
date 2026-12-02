//! HTTP-layer tests for the transport surface.
//!
//! These drive the real router that the desktop shell and the browser UI use:
//! real requests, real extractors, real status codes and the same JSON error
//! bodies. Every temporary directory is a fresh `ATOM_HOME`, so the state the
//! tests act on is the application's own, not a mock.
//!
//! The three behaviours covered here are the ones the transport layer owns and
//! the crate tests below it cannot see:
//!
//! * deleting a model requires `confirm=<model id>` before anything happens;
//! * the Micro export download only serves names on the artifact whitelist;
//! * every `AtomError` variant maps to its documented status and stable code.

use atom_api::{router, ApiError};
use atom_core::AtomError;
use atom_engine::AppState;
use atom_micro::ExportReport;
use atom_models::gguf::fixture::tiny_model;
use atom_models::quant::GGML_TYPE_F16;
use atom_models::{GgufFile, ModelKind, ModelRecord, ModelSummary, Verification};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tower::ServiceExt;

/* ---------------------------------------------------------------- harness --- */

fn state_in(dir: &Path) -> AppState {
    AppState::new(atom_core::Paths::from_root(dir.to_path_buf())).expect("engine starts")
}

struct Reply {
    status: StatusCode,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "expected a JSON body, got {:?}: {e}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

/// Send one request through the real router.
async fn call(app: &Router, request: Request<Body>) -> Reply {
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("the router answers every request");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body = response
        .into_body()
        .collect()
        .await
        .expect("response body is readable")
        .to_bytes()
        .to_vec();
    Reply {
        status,
        content_type,
        body,
    }
}

fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("request builds")
}

fn delete(uri: &str) -> Request<Body> {
    Request::builder()
        .method("DELETE")
        .uri(uri)
        .body(Body::empty())
        .expect("request builds")
}

fn post_json(uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request builds")
}

const MODEL_ID: &str = "fixture-model";

/// Insert a real GGUF into the library, the way an import would, and return its
/// on-disk path. The file lives under `models/`, which is inside the allowlist
/// that model deletion resolves against.
fn insert_model(state: &AppState, dir: &Path) -> PathBuf {
    let path = dir.join("models").join("fixture-f16.gguf");
    std::fs::create_dir_all(path.parent().expect("has a parent")).unwrap();
    std::fs::write(&path, tiny_model(GGML_TYPE_F16)).unwrap();
    let gguf = GgufFile::open(&path).expect("fixture parses as GGUF");
    let summary = ModelSummary::from_gguf(&gguf, 0);
    let record = ModelRecord {
        id: MODEL_ID.into(),
        label: "fixture-f16".into(),
        file_name: "fixture-f16.gguf".into(),
        path: path.display().to_string(),
        size_bytes: std::fs::metadata(&path).unwrap().len(),
        sha256: None,
        verification: Verification::Unverified,
        imported_at: "2026-01-01T00:00:00+00:00".into(),
        kind: ModelKind::Original,
        summary,
        notes: String::new(),
    };
    state
        .inner
        .library
        .write()
        .expect("library lock")
        .insert(record)
        .expect("record is indexed");
    path
}

/* ----------------------------------------------------------------- health --- */

#[tokio::test]
async fn health_answers_from_the_real_router() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state_in(dir.path()));

    let reply = call(&app, get("/api/health")).await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["name"], json!("atom"));
    assert!(body["version"].is_string(), "version is reported");
}

/* ---------------------------------------------------- deletion confirmation --- */

#[tokio::test]
async fn deleting_a_model_without_matching_confirm_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let path = insert_model(&state, dir.path());
    let app = router(state.clone());

    // No query parameter at all.
    let reply = call(&app, delete(&format!("/api/models/{MODEL_ID}"))).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["code"], json!("forbidden"));

    // A confirm value that names some other model is not an acknowledgement.
    let reply = call(
        &app,
        delete(&format!("/api/models/{MODEL_ID}?confirm=some-other-model")),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // Nothing was removed and the file is untouched.
    assert_eq!(state.models().len(), 1, "the model is still in the library");
    assert!(path.is_file(), "the model file was not deleted");
}

#[tokio::test]
async fn confirming_the_id_removes_the_record_and_keeps_the_file_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let path = insert_model(&state, dir.path());
    let app = router(state.clone());

    let reply = call(
        &app,
        delete(&format!("/api/models/{MODEL_ID}?confirm={MODEL_ID}")),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!(body["removed"], json!(MODEL_ID));
    assert_eq!(body["file_deleted"], json!(false));

    assert!(state.models().is_empty(), "the record is gone");
    assert!(path.is_file(), "deleting from the library keeps the file");
}

#[tokio::test]
async fn confirmed_delete_with_delete_file_removes_the_file_too() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let path = insert_model(&state, dir.path());
    let app = router(state.clone());

    let reply = call(
        &app,
        delete(&format!(
            "/api/models/{MODEL_ID}?confirm={MODEL_ID}&delete_file=true"
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["file_deleted"], json!(true));
    assert!(state.models().is_empty());
    assert!(!path.exists(), "the file was deleted from disk");
}

#[tokio::test]
async fn confirmed_delete_of_a_model_that_is_not_there_is_404() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state_in(dir.path()));

    let reply = call(&app, delete("/api/models/ghost?confirm=ghost")).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["code"], json!("not_found"));
}

/* ----------------------------------------------------- export download gate --- */

#[tokio::test]
async fn export_download_refuses_names_that_are_not_exported_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state_in(dir.path()));

    // The whitelist is checked before the project is looked up, so an unknown
    // project still gets 403 rather than 404 for a disallowed name.
    for name in ["library.json", "classifier.json", "secrets.env"] {
        let reply = call(
            &app,
            get(&format!("/api/micro/projects/anything/files/{name}")),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{name} must not be downloadable"
        );
        assert_eq!(reply.json()["code"], json!("forbidden"));
    }
}

#[tokio::test]
async fn export_download_requires_an_export_and_serves_whitelisted_files() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let app = router(state.clone());

    let mut project = state
        .inner
        .micro
        .create("Download test", "", "testing", "esp32s3")
        .expect("project is created");

    // Whitelisted name, real project, but nothing exported yet.
    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/model.bin",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(reply.json()["code"], json!("conflict"));

    // Export two of the whitelisted artifacts and record the export.
    let export_dir = dir.path().join("micro").join("exports").join(&project.id);
    std::fs::create_dir_all(&export_dir).unwrap();
    std::fs::write(export_dir.join("model.bin"), b"ATOMQ1-weights").unwrap();
    std::fs::write(export_dir.join("README.md"), b"# exported model\n").unwrap();
    project.export = Some(ExportReport {
        dir: export_dir.display().to_string(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        files: Vec::new(),
        manifest_path: export_dir.join("manifest.json").display().to_string(),
        manifest_sha256: "0".repeat(64),
        quant_format: "int8".into(),
        compile_check: None,
        total_bytes: 0,
    });
    state
        .inner
        .micro
        .save(&mut project)
        .expect("the project record is saved");

    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/model.bin",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.content_type.as_deref(),
        Some("application/octet-stream")
    );
    assert_eq!(reply.body, b"ATOMQ1-weights");

    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/README.md",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.content_type.as_deref(),
        Some("text/markdown; charset=utf-8")
    );
    assert!(reply.text().contains("exported model"));
}

#[tokio::test]
async fn export_download_refuses_encoded_parent_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let state = state_in(dir.path());
    let app = router(state.clone());

    let mut project = state
        .inner
        .micro
        .create("Traversal test", "", "testing", "esp32s3")
        .expect("project is created");

    // A real export next to a file that must never be downloadable: the export
    // directory holds `model.bin`, and the secret sits one level above it. A
    // decoded `../` segment would reach it if the whitelist were bypassable.
    let export_dir = dir.path().join("micro").join("exports").join(&project.id);
    std::fs::create_dir_all(&export_dir).unwrap();
    std::fs::write(export_dir.join("model.bin"), b"ATOMQ1-weights").unwrap();
    let secret = export_dir.parent().unwrap().join("secrets.env");
    std::fs::write(&secret, b"ATOM_HOME=/root/real-home\n").unwrap();
    project.export = Some(ExportReport {
        dir: export_dir.display().to_string(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        files: Vec::new(),
        manifest_path: export_dir.join("manifest.json").display().to_string(),
        manifest_sha256: "0".repeat(64),
        quant_format: "int8".into(),
        compile_check: None,
        total_bytes: 0,
    });
    state
        .inner
        .micro
        .save(&mut project)
        .expect("the project record is saved");

    // Every spelling that could decode into a parent segment, including one that
    // would reach a whitelisted file name from outside the export directory.
    let attempts = [
        "..%2Fsecrets.env",
        "..%2F..%2F..%2Fsecrets.env",
        "%2E%2E%2Fsecrets.env",
        "..%2Fmodel.bin",
        "%2e%2e%5cmodel.bin",
        "..%5Csecrets.env",
        "model.bin%00.txt",
    ];
    for name in attempts {
        let reply = call(
            &app,
            get(&format!("/api/micro/projects/{}/files/{name}", project.id)),
        )
        .await;
        assert!(
            !reply.status.is_success(),
            "{name} must not be served, got {}",
            reply.status
        );
        assert!(
            !reply.text().contains("ATOM_HOME"),
            "{name} leaked the file above the export directory"
        );
        assert!(
            !reply.text().contains("ATOMQ1-weights"),
            "{name} served weights under a traversed name"
        );
    }

    // The unescaped attempt is refused by the whitelist as well.
    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/..%2F..%2Fsecrets.env",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["code"], json!("forbidden"));

    // The extractor percent-decodes before the whitelist runs, which is what
    // makes the attempts above real traversal strings: a percent-encoded
    // whitelisted name is served as that file.
    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/model%2Ebin",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, b"ATOMQ1-weights");

    // The honest download of the same export still works, so the refusal above
    // is the name check and not a broken route.
    let reply = call(
        &app,
        get(&format!(
            "/api/micro/projects/{}/files/model.bin",
            project.id
        )),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, b"ATOMQ1-weights");
    assert!(
        secret.is_file(),
        "the file above the export dir is untouched"
    );
}

#[tokio::test]
async fn download_of_a_missing_project_is_404() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state_in(dir.path()));

    let reply = call(
        &app,
        get("/api/micro/projects/not-a-project/files/model.bin"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["code"], json!("not_found"));
}

/* ------------------------------------------------------ error status mapping --- */

/// The mapping every client depends on: `AtomError` -> HTTP status + stable code.
/// Variants that no route can reach in this environment (499, 500) are covered
/// here rather than being left untested.
#[tokio::test]
async fn every_atom_error_variant_maps_to_its_documented_status() {
    let cases = [
        (AtomError::Invalid("bad".into()), 400, "invalid_request"),
        (AtomError::Forbidden("no".into()), 403, "forbidden"),
        (AtomError::NotFound("gone".into()), 404, "not_found"),
        (AtomError::Conflict("busy".into()), 409, "conflict"),
        (AtomError::Cancelled("stopped".into()), 499, "cancelled"),
        (AtomError::Unavailable("no pio".into()), 503, "unavailable"),
        (AtomError::Io("disk".into()), 500, "io_error"),
        (AtomError::Parse("bad json".into()), 500, "parse_error"),
        (
            AtomError::Backend("child died".into()),
            500,
            "backend_error",
        ),
        (AtomError::Internal("bug".into()), 500, "internal_error"),
    ];

    for (error, status, code) in cases {
        let expected_message = error.to_string();
        let response = ApiError(error).into_response();
        assert_eq!(
            response.status(),
            StatusCode::from_u16(status).unwrap(),
            "{code} says {status}"
        );
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body is readable")
            .to_bytes();
        let body: Value = serde_json::from_slice(&body).expect("errors are JSON");
        assert_eq!(body["code"], json!(code));
        assert_eq!(body["message"], json!(expected_message));
    }
}

#[tokio::test]
async fn handlers_surface_the_same_codes_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(state_in(dir.path()));

    // 404: an id that is not in the job registry.
    let reply = call(&app, get("/api/jobs/nope")).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["code"], json!("not_found"));

    // 404: an id that is not in the model library.
    let reply = call(&app, get("/api/models/nope")).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.json()["code"], json!("not_found"));

    // 400: a project name below the documented minimum.
    let reply = call(
        &app,
        post_json(
            "/api/micro/projects",
            &json!({ "name": "x", "description": "", "domain": "", "target_id": "esp32s3" }),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["code"], json!("invalid_request"));

    // 403: the deletion gate, over HTTP rather than through the handler.
    let reply = call(&app, delete("/api/models/nope")).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["code"], json!("forbidden"));
}
