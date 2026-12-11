use std::collections::HashSet;

use anyhow::Result;

use crate::core::history_rules::{contains_folded, normalize_tag_names};
use crate::core::model::{HistoryQueryDto, ProfileType, ProfileTypeFilter};

use super::{ClientHistoryStore, LocalRecord};

impl ClientHistoryStore {
    pub fn list(&self, query: &HistoryQueryDto) -> Result<Vec<LocalRecord>> {
        let tag_set: HashSet<String> = match query.tags.as_ref() {
            Some(tags) => normalize_tag_names(tags)
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .collect(),
            None => HashSet::new(),
        };
        let folded_search = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase());
        let page = query.page.max(1) as usize;
        let skip = (page - 1) * 50;

        // 无标签和文本搜索时全部条件都能下推到 SQLite，只读取当前页。
        if tag_set.is_empty()
            && !query.only_untagged
            && folded_search.is_none()
            && query.types.0 & !ProfileTypeFilter::ALL.0 == 0
        {
            let types = query.types.included_types();
            return self.sql_page(query, &types, skip as i64);
        }

        let mut records = self.all()?;
        records.retain(|record| {
            if !query.types.contains(record.profile_type) {
                return false;
            }
            if !tag_set.is_empty() {
                let matches = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.iter().any(|tag| tag_set.contains(tag)))
                    .unwrap_or(false);
                if !matches {
                    return false;
                }
            }
            if query.only_untagged
                && record
                    .tags
                    .as_ref()
                    .map(|tags| !tags.is_empty())
                    .unwrap_or(false)
            {
                return false;
            }
            if let Some(starred) = query.starred
                && record.starred != starred
            {
                return false;
            }
            let activity = if query.sort_by_last_accessed {
                record.last_accessed
            } else {
                record.create_time
            };
            if let Some(after) = query.after
                && activity < after
            {
                return false;
            }
            if let Some(before) = query.before
                && activity >= before
            {
                return false;
            }
            if let Some(modified_after) = query.modified_after
                && record.last_modified < modified_after
            {
                return false;
            }
            if let Some(folded) = &folded_search {
                let text_match = contains_folded(&record.text, folded);
                let title_match = query.search_titles
                    && record
                        .title
                        .as_deref()
                        .is_some_and(|title| contains_folded(title, folded));
                if !text_match && !title_match {
                    return false;
                }
            }
            true
        });
        records.sort_by(|left, right| {
            let (left_time, right_time) = if query.sort_by_last_accessed {
                (left.last_accessed, right.last_accessed)
            } else {
                (left.create_time, right.create_time)
            };
            right_time
                .cmp(&left_time)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(records.into_iter().skip(skip).take(50).collect())
    }

    /// 把类型、星标、时间范围与分页下推到 SQLite，只读取当前页。
    fn sql_page(
        &self,
        query: &HistoryQueryDto,
        types: &[ProfileType],
        skip: i64,
    ) -> Result<Vec<LocalRecord>> {
        use rusqlite::params_from_iter;
        use rusqlite::types::Value;

        let activity = if query.sort_by_last_accessed {
            "LastAccessed"
        } else {
            "CreateTime"
        };
        let mut sql = String::from("SELECT * FROM LocalHistory WHERE 1");
        let mut values = Vec::new();
        if !types.is_empty() {
            sql.push_str(" AND Type IN (");
            for (index, profile_type) in types.iter().enumerate() {
                if index > 0 {
                    sql.push(',');
                }
                sql.push('?');
                values.push(Value::Integer(*profile_type as i32 as i64));
            }
            sql.push(')');
        }
        if let Some(starred) = query.starred {
            sql.push_str(" AND Starred = ?");
            values.push(Value::Integer(starred as i64));
        }
        if let Some(after) = query.after {
            sql.push_str(&format!(" AND {activity} >= ?"));
            values.push(Value::Text(super::storage_time(after)));
        }
        if let Some(before) = query.before {
            sql.push_str(&format!(" AND {activity} < ?"));
            values.push(Value::Text(super::storage_time(before)));
        }
        if let Some(modified_after) = query.modified_after {
            sql.push_str(" AND LastModified >= ?");
            values.push(Value::Text(super::storage_time(modified_after)));
        }
        sql.push_str(&format!(
            " ORDER BY {activity} DESC, ID DESC LIMIT 50 OFFSET ?"
        ));
        values.push(Value::Integer(skip));

        let connection = self.lock()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(values.iter()), super::row_to_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
