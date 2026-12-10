use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use crate::core::history_rules::normalize_tag_names;
use crate::core::model::{
    HistoryQueryDto, HistoryRecordDto, HistoryStatisticsDto, ProfileType, ProfileTypeFilter,
};
use crate::server::db::HARD_CODED_USER_ID;

use super::{HistoryError, HistoryService, parse_profile_id};

impl HistoryService {
    pub async fn get_record(
        &self,
        profile_type: ProfileType,
        hash: &str,
    ) -> Result<Option<HistoryRecordDto>, HistoryError> {
        Ok(self
            .state
            .db
            .get(profile_type, &hash.to_ascii_uppercase())?
            .map(|record| record.to_dto()))
    }

    pub async fn get_record_by_profile_id(
        &self,
        profile_id: &str,
    ) -> Result<Option<HistoryRecordDto>, HistoryError> {
        let Some((profile_type, hash)) = parse_profile_id(profile_id) else {
            return Err(HistoryError::bad_request(
                "Invalid profileId format. Expected format: 'Type-Hash'",
            ));
        };
        if hash.is_empty() {
            return Err(HistoryError::bad_request(
                "Invalid profileId format. Expected format: 'Type-Hash'",
            ));
        }
        self.get_record(profile_type, &hash).await
    }

    pub async fn query(
        &self,
        query: HistoryQueryDto,
    ) -> Result<Vec<HistoryRecordDto>, HistoryError> {
        let mut query = query;
        if query.page < 1 {
            query.page = 1;
        }
        if let (Some(before), Some(after)) = (query.before, query.after)
            && after >= before
        {
            return Err(HistoryError::bad_request("after must be less than before"));
        }

        let tag_names = match query.tags.as_ref() {
            Some(tags) => normalize_tag_names(tags).map_err(HistoryError::BadRequest)?,
            None => Vec::new(),
        };
        if !tag_names.is_empty() && query.only_untagged {
            return Err(HistoryError::bad_request(
                "A tag and untagged filter cannot be combined.",
            ));
        }
        let tag_set: HashSet<String> = tag_names.into_iter().collect();

        let mut records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let included_types = query.types.included_types();
        if query.types != ProfileTypeFilter::ALL && included_types.is_empty() {
            return Ok(Vec::new());
        }

        let search_text = query
            .search_text
            .as_deref()
            .filter(|value| !value.is_empty());
        let folded_text = search_text.map(ascii_lower);
        let folded_title = search_text.map(|term| {
            let normalized: String = term.nfc().collect();
            ascii_lower(&normalized)
        });

        records.retain(|record| {
            if !query.types.contains(record.profile_type) {
                return false;
            }
            if !tag_set.is_empty() {
                let matches_tag = record
                    .tags
                    .as_ref()
                    .map(|tags| tags.iter().any(|tag| tag_set.contains(tag)))
                    .unwrap_or(false);
                if !matches_tag {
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
            if let Some(modified_after) = query.modified_after
                && record.last_modified < modified_after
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
            if let Some(folded) = &folded_text
                && !ascii_lower(&record.text).contains(folded)
            {
                let title_matches = query.search_titles
                    && folded_title.as_ref().is_some_and(|title_term| {
                        record
                            .title
                            .as_deref()
                            .map(ascii_lower)
                            .map(|title| title.contains(title_term))
                            .unwrap_or(false)
                    });
                if !title_matches {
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

        let page_size = 50i64;
        let skip = (query.page as i64 - 1) * page_size;
        Ok(records
            .into_iter()
            .skip(skip.max(0) as usize)
            .take(page_size as usize)
            .map(|record| record.to_dto())
            .collect())
    }

    pub async fn statistics(&self) -> Result<HistoryStatisticsDto, HistoryError> {
        let records = self.state.db.all_for_user(HARD_CODED_USER_ID)?;
        let total_count = records.len() as i32;
        let starred_count = records.iter().filter(|record| record.starred).count() as i32;
        let deleted_count = records.iter().filter(|record| record.is_deleted).count() as i32;
        let active_count = total_count - deleted_count;
        let total_file_size_bytes = self.state.history_data_size_bytes().await;
        let mut total_file_size_mb = total_file_size_bytes as f64 / (1024.0 * 1024.0);
        total_file_size_mb = (total_file_size_mb * 100.0).round_ties_even() / 100.0;
        if total_file_size_bytes > 0 && total_file_size_mb == 0.0 {
            total_file_size_mb = 0.01;
        }
        Ok(HistoryStatisticsDto {
            active_count,
            starred_count,
            deleted_count,
            total_count,
            total_file_size_mb,
        })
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
