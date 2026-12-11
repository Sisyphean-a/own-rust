use hmac::{Hmac, Mac};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Method, Url};
use sha2::{Digest, Sha256};

use crate::client::api::ApiResult;

use super::S3Client;

impl S3Client {
    fn path_style(&self) -> bool {
        self.force_path_style || !self.endpoint.path().trim_matches('/').is_empty()
    }

    fn bucket_base_path(&self) -> String {
        let prefix = self.endpoint.path().trim_end_matches('/');
        if self.path_style() {
            format!("{}/{}/", prefix, self.bucket)
        } else {
            format!("{prefix}/")
        }
    }

    fn request_parts(&self, key: Option<&str>, query: &[(&str, &str)]) -> (String, String, String) {
        let encoded_key = key
            .map(|key| aws_uri_encode(key, false))
            .unwrap_or_default();
        let base = if key.is_some() {
            self.bucket_base_path()
        } else {
            self.bucket_base_path().trim_end_matches('/').to_string() + "/"
        };
        let path = if encoded_key.is_empty() {
            base
        } else {
            format!("{base}{encoded_key}")
        };
        let host = if self.path_style() {
            endpoint_authority(&self.endpoint)
        } else {
            let port = self
                .endpoint
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}.{}{}",
                self.bucket,
                self.endpoint.host_str().unwrap_or_default(),
                port
            )
        };
        let mut encoded_query: Vec<(String, String)> = query
            .iter()
            .map(|(key, value)| (aws_uri_encode(key, true), aws_uri_encode(value, true)))
            .collect();
        encoded_query.sort();
        let query_string = encoded_query
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!(
            "{}://{}{}{}",
            self.endpoint.scheme(),
            host,
            path,
            if query_string.is_empty() {
                String::new()
            } else {
                format!("?{query_string}")
            }
        );
        (url, path, query_string)
    }

    pub(super) async fn signed_request(
        &self,
        method: Method,
        key: Option<&str>,
        query: &[(&str, &str)],
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> ApiResult<reqwest::Response> {
        let (url, path, query_string) = self.request_parts(key, query);
        let host = if self.path_style() {
            endpoint_authority(&self.endpoint)
        } else {
            let port = self
                .endpoint
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            format!(
                "{}.{}{}",
                self.bucket,
                self.endpoint.host_str().unwrap_or_default(),
                port
            )
        };
        // 签名只需要载荷哈希；直接借用 body，避免为大文件额外复制一份。
        let payload_hash = hex::encode(Sha256::digest(body.as_deref().unwrap_or_default()));
        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = now.format("%Y%m%d").to_string();
        let canonical_headers =
            format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.as_str(),
            path,
            query_string,
            canonical_headers,
            signed_headers,
            payload_hash
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical_request.as_bytes()))
        );
        let signature = sign_v4(&self.secret_key, &date, &self.region, &string_to_sign);
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.access_key
        );
        let mut request = self
            .http
            .request(method, &url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash)
            .header(AUTHORIZATION, authorization);
        if let Some(content_type) = content_type {
            request = request.header(CONTENT_TYPE, content_type);
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        Ok(request.send().await?)
    }
}

fn endpoint_authority(endpoint: &Url) -> String {
    let host = endpoint.host_str().unwrap_or_default();
    match endpoint.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

fn aws_uri_encode(value: &str, encode_slash: bool) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else if *byte == b'/' && !encode_slash {
            out.push('/');
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn sign_v4(secret: &str, date: &str, region: &str, string_to_sign: &str) -> String {
    let key = format!("AWS4{secret}");
    let date_key = hmac_sha256(key.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, b"s3");
    let signing_key = hmac_sha256(&service_key, b"aws4_request");
    hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}
