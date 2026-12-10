use std::fs;

use sha2::{Digest, Sha256};

use crate::core::model::Timestamp;

use super::*;

#[test]
fn text_threshold_uses_utf16_units() {
    let short = Profile::from_text("abc");
    let dto_text = match &short {
        Profile::Text(profile) => profile.text.clone(),
        _ => unreachable!(),
    };
    assert_eq!(dto_text, "abc");

    let long_text = "a".repeat(TEXT_TRANSFER_THRESHOLD + 1);
    let long = Profile::from_text(long_text.clone());
    match long {
        Profile::Text(profile) => {
            assert!(profile.has_data);
            assert_eq!(profile.text.encode_utf16().count(), TEXT_TRANSFER_THRESHOLD);
            assert_eq!(profile.full_text.as_deref(), Some(long_text.as_str()));
        }
        _ => unreachable!(),
    }
}

#[test]
fn text_hash_is_utf8_content_hash() {
    let mut profile = Profile::from_text("你好");
    let dto = {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(profile.to_dto()).unwrap()
    };
    assert_eq!(dto.hash, hash::sha256_text_upper("你好"));
    assert_eq!(dto.size, Some(2));
}

#[test]
fn file_hash_combines_name_and_content() {
    let hash = combine_file_hash("a.txt", &"A".repeat(64)).unwrap();
    let expected = hash::sha256_text_upper(&format!("a.txt|{}", "A".repeat(64)));
    assert_eq!(hash, expected);
}

#[test]
fn group_hash_shape_matches_official() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("folder");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("a.txt"), b"hello").unwrap();
    fs::write(dir.join("sub/b.bin"), b"world").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let profile = runtime
        .block_on(Profile::from_local_group(
            vec![dir.clone()],
            FileFilterConfig::default(),
        ))
        .unwrap();
    let hash = profile.hash().unwrap().to_string();

    let entries = vec![
        ("folder/".to_string(), true, 0i64, None),
        ("folder/sub/".to_string(), true, 0, None),
        (
            "folder/a.txt".to_string(),
            false,
            5,
            Some(hash::sha256_text_upper("hello")),
        ),
        (
            "folder/sub/b.bin".to_string(),
            false,
            5,
            Some(hash::sha256_text_upper("world")),
        ),
    ];
    let mut sorted = entries;
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut hasher = Sha256::new();
    for (name, is_dir, length, content) in sorted {
        let line = if is_dir {
            format!("D|{name}\0")
        } else {
            format!(
                "F|{name}|{length}|{}\0",
                content.unwrap().to_ascii_uppercase()
            )
        };
        hasher.update(line.as_bytes());
    }
    assert_eq!(hash, hex::encode_upper(hasher.finalize()));
}

#[tokio::test]
async fn group_transfer_roundtrip_through_dto() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("folder");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.txt"), b"hello").unwrap();
    std::fs::write(dir.join("sub/b.bin"), b"world").unwrap();
    let mut profile = Profile::from_local_group(vec![dir], FileFilterConfig::default())
        .await
        .unwrap();
    let dto = profile.to_dto().await.unwrap();
    let file = profile
        .prepare_transfer_data(temp.path())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(file.hash.len(), 64);

    let mut remote = Profile::from_dto(&dto).unwrap();
    remote.set_transfer_data(&file, true).await.unwrap();
    let local = remote.localize().await.unwrap();
    assert_eq!(local.file_paths.len(), 1);
    assert!(local.file_paths[0].join("a.txt").is_file());
}

#[tokio::test]
async fn text_transfer_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let text = "x".repeat(TEXT_TRANSFER_THRESHOLD + 10);
    let mut profile = Profile::from_text(text.clone());
    let dto = profile.to_dto().await.unwrap();
    let file = profile
        .prepare_transfer_data(temp.path())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(file.hash, hash::sha256_text_upper(&text));
    let mut remote = Profile::from_dto(&dto).unwrap();
    remote.set_transfer_data(&file, true).await.unwrap();
    assert_eq!(remote.read_full_text().await.unwrap(), text);
}

#[test]
fn timestamp_roundtrip_in_persistent_info() {
    let timestamp = Timestamp::parse("2026-01-02T03:04:05+08:00").unwrap();
    assert_eq!(timestamp.format_dotnet(), "2026-01-02T03:04:05+08:00");
}
