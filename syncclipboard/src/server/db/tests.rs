use super::*;

fn sample() -> HistoryRecord {
    HistoryRecord {
        id: 0,
        user_id: HARD_CODED_USER_ID.into(),
        profile_type: ProfileType::Text,
        text: "hello".into(),
        size: 5,
        transfer_data_file: String::new(),
        transfer_data_hash: None,
        file_paths: vec![],
        hash: "A".repeat(64),
        create_time: Timestamp::utc_now(),
        last_accessed: Timestamp::utc_now(),
        last_modified: Timestamp::utc_now(),
        starred: false,
        pinned: false,
        from: String::new(),
        tags: None,
        title: None,
        extra_data: None,
        version: 0,
        is_deleted: false,
    }
}

#[test]
fn reads_database_created_by_official_ef_core() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("history.db");
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE HistoryRecords (
                    ID INTEGER PRIMARY KEY AUTOINCREMENT,
                    UserId TEXT NOT NULL,
                    Type INTEGER NOT NULL,
                    Text TEXT NOT NULL,
                    Size INTEGER NOT NULL,
                    TransferDataFile TEXT NOT NULL,
                    TransferDataSha256 TEXT NOT NULL,
                    TransferDataMd5 TEXT NOT NULL,
                    FilePaths TEXT NOT NULL,
                    Hash TEXT NOT NULL,
                    CreateTime TEXT NOT NULL,
                    LastAccessed TEXT NOT NULL,
                    LastModified TEXT NOT NULL,
                    Stared INTEGER NOT NULL,
                    Pinned INTEGER NOT NULL,
                    "From" TEXT NOT NULL,
                    Tags TEXT,
                    ExtraData TEXT,
                    Version INTEGER NOT NULL,
                    IsDeleted INTEGER NOT NULL,
                    TransferDataHash TEXT,
                    Title TEXT
                );
                "#,
            )
            .unwrap();
        connection
            .execute(
                r#"INSERT INTO HistoryRecords
                   (UserId, Type, Text, Size, TransferDataFile, TransferDataSha256, TransferDataMd5,
                    FilePaths, Hash, CreateTime, LastAccessed, LastModified, Stared, Pinned,
                    "From", Tags, ExtraData, Version, IsDeleted, TransferDataHash, Title)
                   VALUES ('default_user', 0, 'hello', 5, '', '', '', '[]', ?1,
                           '2026-12-09 15:40:00', '2026-12-09 15:41:00', '2026-12-09 15:42:00',
                           1, 0, '', '["tag"]', NULL, 3, 0, NULL, 'title')"#,
                params!["A".repeat(64)],
            )
            .unwrap();
    }

    let db = HistoryDb::open(&path).unwrap();
    let record = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
    assert_eq!(record.text, "hello");
    assert!(record.starred);
    assert_eq!(record.title.as_deref(), Some("title"));
    assert_eq!(record.tags, Some(vec!["tag".to_string()]));
    assert_eq!(record.version, 3);
    // EF 存储的 UTC 时间不带时区，必须按 UTC 解析。
    assert_eq!(
        record
            .create_time
            .utc()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        "2026-12-09T15:40:00"
    );
    let dto = record.to_dto();
    assert!(dto.create_time.format_dotnet().ends_with("+00:00"));

    // 写回同样使用官方列名。
    let mut record = record;
    record.title = Some("updated".into());
    db.update(&record).unwrap();
    let again = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
    assert_eq!(again.title.as_deref(), Some("updated"));

    // 官方 EF Core 迁移历史被标记为已完成，可双向切换服务端。
    let connection = Connection::open(&path).unwrap();
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM \"__EFMigrationsHistory\"",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 5);
}

#[test]
fn insert_get_and_update() {
    let temp = tempfile::tempdir().unwrap();
    let db = HistoryDb::open(temp.path().join("history.db")).unwrap();
    let saved = db.insert(&sample()).unwrap();
    assert!(saved.id > 0);
    let found = db.get(ProfileType::Text, &"a".repeat(64)).unwrap().unwrap();
    assert_eq!(found.text, "hello");

    let mut updated = found.clone();
    updated.tags = Some(vec!["a".into()]);
    updated.title = Some("t".into());
    updated.starred = true;
    db.update(&updated).unwrap();
    let again = db.get(ProfileType::Text, &"A".repeat(64)).unwrap().unwrap();
    assert_eq!(again.tags, Some(vec!["a".into()]));
    assert!(again.starred);
}

#[test]
fn query_page_filters_and_paginates_in_sql() {
    let temp = tempfile::tempdir().unwrap();
    let db = HistoryDb::open(temp.path().join("history.db")).unwrap();
    for index in 0..6u32 {
        let mut record = sample();
        record.hash = format!("{index:064X}");
        record.text = format!("item {index}");
        record.starred = index.is_multiple_of(2);
        record.create_time = Timestamp::from_unix_seconds(1_000 + index as i64);
        record.last_accessed = Timestamp::from_unix_seconds(2_000 + index as i64);
        record.last_modified = record.create_time;
        db.insert(&record).unwrap();
    }

    let page = db
        .query_page(
            HARD_CODED_USER_ID,
            &HistoryPageQuery {
                types: Vec::new(),
                starred: None,
                before: None,
                after: None,
                modified_after: None,
                sort_by_last_accessed: false,
                limit: 2,
                offset: 2,
            },
        )
        .unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].text, "item 3");
    assert_eq!(page[1].text, "item 2");

    let starred = db
        .query_page(
            HARD_CODED_USER_ID,
            &HistoryPageQuery {
                types: Vec::new(),
                starred: Some(true),
                before: None,
                after: None,
                modified_after: None,
                sort_by_last_accessed: true,
                limit: 10,
                offset: 0,
            },
        )
        .unwrap();
    assert_eq!(starred.len(), 3);
    assert_eq!(starred[0].text, "item 4");

    let recent = db
        .query_page(
            HARD_CODED_USER_ID,
            &HistoryPageQuery {
                types: Vec::new(),
                starred: None,
                before: None,
                after: Some(Timestamp::from_unix_seconds(1_003)),
                modified_after: None,
                sort_by_last_accessed: false,
                limit: 10,
                offset: 0,
            },
        )
        .unwrap();
    assert_eq!(recent.len(), 3);
    assert_eq!(recent[0].text, "item 5");
    assert_eq!(recent[1].text, "item 4");
    assert_eq!(recent[2].text, "item 3");

    let images = db
        .query_page(
            HARD_CODED_USER_ID,
            &HistoryPageQuery {
                types: vec![ProfileType::Image],
                starred: None,
                before: None,
                after: None,
                modified_after: None,
                sort_by_last_accessed: false,
                limit: 10,
                offset: 0,
            },
        )
        .unwrap();
    assert!(images.is_empty());
}
