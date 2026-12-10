use std::collections::HashSet;

use anyhow::Result;

use crate::core::history_rules::normalize_tag_names;
use crate::core::model::HistoryQueryDto;

use super::{ClientHistoryStore, LocalRecord};

impl ClientHistoryStore {
    pub fn list(&self, query: &HistoryQueryDto) -> Result<Vec<LocalRecord>> {
        let mut records = self.all()?;
        let tag_set: HashSet<String> = match query.tags.as_ref() {
            Some(tags) => normalize_tag_names(tags)
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .collect(),
            None => HashSet::new(),
        };
        let search = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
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
            if let Some(search) = search {
                let folded = ascii_lower(search);
                let text_match = ascii_lower(&record.text).contains(&folded);
                let title_match = query.search_titles
                    && record
                        .title
                        .as_deref()
                        .map(ascii_lower)
                        .map(|title| title.contains(&folded))
                        .unwrap_or(false);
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
        let page = query.page.max(1) as usize;
        let skip = (page - 1) * 50;
        Ok(records.into_iter().skip(skip).take(50).collect())
    }
}

fn ascii_lower(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_uppercase() {
                character.to_ascii_lowercase()
            } else {
                character
            }
        })
        .collect()
}
