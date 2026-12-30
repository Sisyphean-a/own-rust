//! 服务端 HTTP / WebDAV / 历史协议契约测试。

use std::net::SocketAddr;

use reqwest::StatusCode;
use reqwest::header::WWW_AUTHENTICATE;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use syncclipboard::core::hash;
use syncclipboard::core::model::{ProfileDto, ProfileType, TRANSFER_DATA_HASH_HEADER};
use syncclipboard::server::config::{ConfigOverrides, ServerConfig};
use syncclipboard::server::state::ServerState;
use tempfile::TempDir;
use tokio::task::JoinHandle;

struct TestServer {
    base: String,
    temp: TempDir,
    handle: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_server() -> TestServer {
    start_with_password("pass").await
}

async fn start_with_password(password: &str) -> TestServer {
    let temp = tempfile::tempdir().unwrap();
    let config = ServerConfig::load(ConfigOverrides {
        content_root: Some(temp.path().to_path_buf()),
        port: Some(0),
        bind_address: Some("127.0.0.1".into()),
        username: Some("user".into()),
        password: Some(password.into()),
        ..Default::default()
    })
    .unwrap();
    let state = ServerState::new(config).await.unwrap();
    let app = syncclipboard::server::api::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    TestServer {
        base: format!("http://{addr}"),
        temp,
        handle,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

impl TestServer {
    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        client()
            .request(method, format!("{}{}", self.base, path))
            .basic_auth("user", Some("pass"))
    }
}

fn dotnet_time() -> String {
    "2026-12-09T23:40:00+08:00".to_string()
}

fn history_form(hash: &str, profile_type: &str, text: &str, size: i64, has_data: bool) -> Form {
    Form::new()
        .text("hash", hash.to_string())
        .text("type", profile_type.to_string())
        .text("createTime", dotnet_time())
        .text("lastModified", dotnet_time())
        .text("lastAccessed", dotnet_time())
        .text("starred", "False")
        .text("pinned", "False")
        .text("version", "0")
        .text("isDeleted", "False")
        .text("text", text.to_string())
        .text("size", size.to_string())
        .text("hasData", if has_data { "True" } else { "False" })
}

#[tokio::test]
async fn basic_auth_checks_the_complete_password_and_scheme() {
    let server = start_with_password("part:two").await;
    let url = format!("{}/", server.base);
    let client = client();
    let response = client
        .get(&url)
        .basic_auth("user", Some("part:two"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let server = start_server().await;
    let url = format!("{}/", server.base);
    let response = client
        .get(&url)
        .basic_auth("user", Some("pass:extra"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    for (scheme, expected) in [
        ("bAsIc ", StatusCode::OK),
        ("BasicX", StatusCode::UNAUTHORIZED),
    ] {
        let response = client
            .get(&url)
            .header("Authorization", format!("{scheme}dXNlcjpwYXNz"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn failed_start_does_not_initialize_storage() {
    let temp = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    for https in [false, true] {
        let config = ServerConfig::load(ConfigOverrides {
            content_root: Some(temp.path().to_owned()),
            bind_address: Some("127.0.0.1".into()),
            port: Some(listener.local_addr().unwrap().port()),
            enable_https: Some(https),
            username: Some("user".into()),
            password: Some("pass".into()),
            ..Default::default()
        })
        .unwrap();
        let data_root = config.data_root();
        let error = syncclipboard::server::run(config).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(if https { "证书" } else { "监听" })
        );
        assert!(!data_root.exists());
    }
}

#[tokio::test]
async fn authentication_and_core_endpoints() {
    let server = start_server().await;
    let response = client()
        .get(format!("{}/", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response
            .headers()
            .get(WWW_AUTHENTICATE)
            .unwrap()
            .to_str()
            .unwrap(),
        "Basic realm=\"SyncClipboard\""
    );

    let response = client()
        .get(format!("{}/", server.base))
        .basic_auth("user", Some("bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let root = server
        .request(reqwest::Method::GET, "/")
        .send()
        .await
        .unwrap();
    assert_eq!(
        root.headers()[reqwest::header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(root.text().await.unwrap(), "Server is running.");

    let version = server
        .request(reqwest::Method::GET, "/api/version")
        .send()
        .await
        .unwrap();
    assert_eq!(
        version.headers()[reqwest::header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(version.text().await.unwrap(), "3.3.5");

    let capabilities: Value = server
        .request(reqwest::Method::GET, "/api/capabilities")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        capabilities,
        json!({"historySync": true, "historyTags": true, "historyTitle": true})
    );

    let time: String = server
        .request(reqwest::Method::GET, "/api/time")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(time.contains('T'));

    // WebDAV 方法与 /file 目录创建。
    let propfind = server
        .request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), "/")
        .send()
        .await
        .unwrap();
    assert_eq!(propfind.status(), StatusCode::OK);
    let mkcol = server
        .request(reqwest::Method::from_bytes(b"MKCOL").unwrap(), "/file")
        .send()
        .await
        .unwrap();
    assert_eq!(mkcol.status(), StatusCode::OK);
    // WebDAV DirectoryExist / DirectoryDelete 会使用带尾斜杠的目录 URL。
    let propfind_dir = server
        .request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), "/file/")
        .send()
        .await
        .unwrap();
    assert_eq!(propfind_dir.status(), StatusCode::OK);

    // 初始 profile：空文本，hash 为空内容的 SHA-256。
    let empty: Value = server
        .request(reqwest::Method::GET, "/SyncClipboard.json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        empty,
        json!({
            "type": "Text",
            "hash": hash::sha256_hex_upper(b""),
            "text": "",
            "hasData": false,
            "dataName": null,
            "size": 0
        })
    );
}

#[tokio::test]
async fn short_text_profile_and_history_versioning() {
    let server = start_server().await;
    let text = "hello";
    let text_hash = hash::sha256_text_upper(text);

    let form = history_form(&text_hash, "Text", text, 5, false);
    let response = server
        .request(reqwest::Method::POST, "/api/history")
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let record: Value = response.json().await.unwrap();
    assert_eq!(record["type"], "Text");
    assert_eq!(record["hash"], text_hash);
    assert_eq!(record["version"], 0);
    assert_eq!(record["hasData"], false);
    assert!(
        record["createTime"].as_str().unwrap().ends_with("+00:00"),
        "服务端时间应输出 UTC 偏移: {record}"
    );

    let dto = ProfileDto {
        profile_type: ProfileType::Text,
        hash: text_hash.clone(),
        text: text.into(),
        has_data: false,
        size: Some(5),
        ..Default::default()
    };
    let response = server
        .request(reqwest::Method::PUT, "/SyncClipboard.json")
        .json(&dto)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let current: ProfileDto = server
        .request(reqwest::Method::GET, "/SyncClipboard.json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current.hash, text_hash);
    assert!(current.synced_at.is_some());

    // 磁盘存储使用官方 System.Text.Json 默认的 PascalCase，HTTP 才使用 camelCase。
    let stored =
        std::fs::read_to_string(server.temp.path().join("server").join("SyncClipboard.json"))
            .unwrap();
    assert!(stored.starts_with(r#"{"Type":"Text","Hash":"#), "{stored}");
    assert!(stored.contains(r#""DataName":null"#));

    // 同 hash 再次写入当前 profile：历史 version + 1，返回 200。
    let response = server
        .request(reqwest::Method::PUT, "/SyncClipboard.json")
        .json(&dto)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let record: Value = server
        .request(
            reqwest::Method::GET,
            &format!("/api/history/Text-{text_hash}"),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(record["version"], 2);

    // 查询接口支持 multipart 表单，且返回 camelCase 字段。
    let query = Form::new()
        .text("Page", "1")
        .text("Types", "All")
        .text("SearchText", "HEL")
        .text("Starred", "")
        .text("SortByLastAccessed", "False");
    let records: Value = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["text"], text);

    // 无内容却有传输 hash 必须拒绝。
    let bad = ProfileDto {
        profile_type: ProfileType::Text,
        hash: text_hash.clone(),
        text: text.into(),
        has_data: false,
        transfer_data_hash: Some(hash::sha256_hex_upper(b"x")),
        size: Some(5),
        ..Default::default()
    };
    let response = server
        .request(reqwest::Method::PUT, "/SyncClipboard.json")
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let statistics: Value = server
        .request(reqwest::Method::GET, "/api/history/statistics")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(statistics["totalCount"], 1);
    assert_eq!(statistics["activeCount"], 1);
    assert!(statistics.get("totalFileSizeMB").is_some());
}

#[tokio::test]
async fn long_text_transfer_data_roundtrip() {
    let server = start_server().await;
    let text = "x".repeat(10250);
    let text_hash = hash::sha256_text_upper(&text);
    let data_name = "long.txt";

    let response = server
        .request(reqwest::Method::PUT, &format!("/file/{data_name}"))
        .body(text.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let dto = ProfileDto {
        profile_type: ProfileType::Text,
        hash: text_hash.clone(),
        text: text[..10240].to_string(),
        has_data: true,
        data_name: Some(data_name.into()),
        transfer_data_hash: Some(text_hash.clone()),
        size: Some(10250),
        ..Default::default()
    };
    let response = server
        .request(reqwest::Method::PUT, "/SyncClipboard.json")
        .json(&dto)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let current: ProfileDto = server
        .request(reqwest::Method::GET, "/SyncClipboard.json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(current.has_data);
    assert_eq!(current.data_name.as_deref(), Some(data_name));
    assert_eq!(
        current.transfer_data_hash.as_deref(),
        Some(text_hash.as_str())
    );

    let downloaded = server
        .request(reqwest::Method::GET, &format!("/file/{data_name}"))
        .send()
        .await
        .unwrap();
    assert_eq!(downloaded.status(), StatusCode::OK);
    assert_eq!(downloaded.text().await.unwrap(), text);

    let response = server
        .request(
            reqwest::Method::GET,
            &format!("/api/history/Text-{text_hash}/data"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(TRANSFER_DATA_HASH_HEADER).unwrap(),
        text_hash.as_str()
    );
    assert_eq!(response.text().await.unwrap(), text);

    let head = server
        .request(reqwest::Method::HEAD, &format!("/file/{data_name}"))
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert!(head.text().await.unwrap().is_empty());

    let invalid = server
        .request(reqwest::Method::GET, "/file/a%2Fb")
        .send()
        .await
        .unwrap();
    assert!(
        invalid.status() == StatusCode::BAD_REQUEST || invalid.status() == StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn history_upload_data_record_and_update_conflict() {
    let server = start_server().await;
    let payload = b"\x00\x01binary-content\xff".to_vec();
    let content_hash = hash::sha256_hex_upper(&payload);
    let file_name = "sample.bin";
    let profile_hash =
        syncclipboard::core::profile::combine_file_hash(file_name, &content_hash).unwrap();

    let form = history_form(&profile_hash, "File", file_name, payload.len() as i64, true).part(
        "data",
        Part::bytes(payload.clone())
            .file_name(file_name)
            .mime_str("application/octet-stream")
            .unwrap(),
    );
    let response = server
        .request(reqwest::Method::POST, "/api/history")
        .header(TRANSFER_DATA_HASH_HEADER, &content_hash)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let record: Value = response.json().await.unwrap();
    assert_eq!(record["type"], "File");
    assert_eq!(record["hasData"], true);
    assert_eq!(record["hash"], profile_hash);

    let data = server
        .request(
            reqwest::Method::GET,
            &format!("/api/history/File-{profile_hash}/data"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(data.status(), StatusCode::OK);
    assert_eq!(
        data.headers().get(TRANSFER_DATA_HASH_HEADER).unwrap(),
        content_hash.as_str()
    );
    assert_eq!(data.bytes().await.unwrap().as_ref(), payload.as_slice());

    // PATCH 标签、标题、星标，版本增加。
    let patch = json!({
        "tags": ["工作", "important"],
        "title": "示例",
        "starred": true,
        "pinned": true,
        "isDelete": false,
        "version": 1,
        "lastModified": "2026-12-09T23:41:00+08:00",
        "lastAccessed": "2026-12-09T23:41:00+08:00"
    });
    let response = server
        .request(
            reqwest::Method::PATCH,
            &format!("/api/history/File/{profile_hash}"),
        )
        .json(&patch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated: Value = response.json().await.unwrap();
    assert_eq!(updated["version"], 1);
    assert_eq!(updated["tags"], json!(["important", "工作"]));
    assert_eq!(updated["title"], "示例");
    assert_eq!(updated["isDelete"], false);

    // 低版本且时间接近：409，返回服务端状态。
    let stale =
        json!({"starred": false, "version": 0, "lastModified": "2026-12-09T23:41:30+08:00"});
    let response = server
        .request(
            reqwest::Method::PATCH,
            &format!("/api/history/File/{profile_hash}"),
        )
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let server_state: Value = response.json().await.unwrap();
    assert_eq!(server_state["version"], 1);
    assert_eq!(server_state["starred"], true);

    // 软删除后历史查询仍可看到，但数据目录已删，数据接口返回 422。
    let delete = json!({"isDelete": true, "version": 2});
    let response = server
        .request(
            reqwest::Method::PATCH,
            &format!("/api/history/File/{profile_hash}"),
        )
        .json(&delete)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = server
        .request(
            reqwest::Method::GET,
            &format!("/api/history/File-{profile_hash}/data"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Value = response.json().await.unwrap();
    assert_eq!(problem["code"], "history_data_invalid");

    // 重新上传同一内容需要携带数据，服务端恢复记录。
    let form = history_form(&profile_hash, "File", file_name, payload.len() as i64, true).part(
        "data",
        Part::bytes(payload.clone())
            .file_name(file_name)
            .mime_str("application/octet-stream")
            .unwrap(),
    );
    let response = server
        .request(reqwest::Method::POST, "/api/history")
        .header(TRANSFER_DATA_HASH_HEADER, &content_hash)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let restored: Value = response.json().await.unwrap();
    assert_eq!(restored["isDeleted"], false);
    assert!(restored["version"].as_i64().unwrap() >= 3);
}

#[tokio::test]
async fn invalid_and_unsupported_requests() {
    let server = start_server().await;

    let response = server
        .request(reqwest::Method::POST, "/api/history")
        .body("not multipart")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let response = server
        .request(reqwest::Method::POST, "/api/history")
        .multipart(Form::new().text("type", "None").text("hash", "A"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = server
        .request(reqwest::Method::GET, "/api/history/BadFormat")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = server
        .request(reqwest::Method::GET, "/api/history/Text-NOTFOUND")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = server
        .request(reqwest::Method::POST, "/api/history/query")
        .form(&[
            ("Page", "1"),
            ("After", "2026-01-02T00:00:00+00:00"),
            ("Before", "2026-01-01T00:00:00+00:00"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = server
        .request(reqwest::Method::GET, "/api/history/Text-abc/data")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = server
        .request(reqwest::Method::DELETE, "/api/history/clear")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["deleted"], 0);
}

#[tokio::test]
async fn history_query_filters_tags_and_starred() {
    let server = start_server().await;
    let hash_a = hash::sha256_text_upper("alpha");
    let hash_b = hash::sha256_text_upper("beta");
    for (hash, text) in [(&hash_a, "alpha"), (&hash_b, "beta")] {
        let response = server
            .request(reqwest::Method::POST, "/api/history")
            .multipart(history_form(hash, "Text", text, text.len() as i64, false))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let response = server
        .request(
            reqwest::Method::PATCH,
            &format!("/api/history/Text/{hash_a}"),
        )
        .json(&json!({"tags": ["tag1"], "starred": true, "version": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let query = Form::new()
        .text("Page", "1")
        .text("Tags", "[\"tag1\"]")
        .text("Types", "All");
    let records: Value = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["hash"], hash_a);

    let query = Form::new().text("Starred", "True");
    let records: Value = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);

    let query = Form::new().text("OnlyUntagged", "True");
    let records: Value = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["hash"], hash_b);

    let query = Form::new()
        .text("Tags", "[\"tag1\"]")
        .text("OnlyUntagged", "True");
    let response = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let query = Form::new().text("Tags", "[\"\"]");
    let response = server
        .request(reqwest::Method::POST, "/api/history/query")
        .multipart(query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn file_folder_delete_and_recreate() {
    let server = start_server().await;
    let response = server
        .request(reqwest::Method::PUT, "/file/temp.bin")
        .body("abc")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = server
        .request(reqwest::Method::DELETE, "/file")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = server
        .request(reqwest::Method::PUT, "/file/temp2.bin")
        .body("abc")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
