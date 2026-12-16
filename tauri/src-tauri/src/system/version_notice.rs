use crate::types::Lang;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionNotice {
    None,
    WhatsNew { version: String, notes: Vec<String> },
    Toast { message: String },
}

/// Pure decision function ported directly from `app/src/main/system/version-notice.ts`.
pub fn decide_version_notice(
    previous_run_version: Option<&str>,
    current_version: &str,
    notes: Option<&[String]>,
    lang: Lang,
) -> VersionNotice {
    let Some(prev) = previous_run_version else {
        return VersionNotice::None;
    };
    if prev == current_version {
        return VersionNotice::None;
    }
    if let Some(items) = notes {
        if !items.is_empty() {
            return VersionNotice::WhatsNew {
                version: current_version.to_string(),
                notes: items.to_vec(),
            };
        }
    }
    let message = match lang {
        Lang::Ja => format!("Shiori を v{current_version} に更新しました"),
        Lang::En => format!("Shiori updated to v{current_version}"),
    };
    VersionNotice::Toast { message }
}

/// Checks if the app version changed since `previous_run_version`.
/// Returns `Some(current_version)` only when upgrading from a known previous version
/// (fresh installs with `None` return `None`, matching `version-notice.ts`).
pub fn upgraded_to_version(
    previous_run_version: Option<&str>,
    current_version: &str,
) -> Option<String> {
    match previous_run_version {
        Some(prev) if prev != current_version => Some(current_version.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_version_notice_matches_all_electron_cases() {
        let notes = vec!["機能を追加しました".to_string()];

        assert_eq!(
            decide_version_notice(Some("1.1.3"), "1.1.3", Some(&notes), Lang::Ja),
            VersionNotice::None
        );
        assert_eq!(
            decide_version_notice(None, "1.1.3", Some(&notes), Lang::Ja),
            VersionNotice::None
        );
        assert_eq!(
            decide_version_notice(Some("1.1.2"), "1.1.3", Some(&notes), Lang::Ja),
            VersionNotice::WhatsNew {
                version: "1.1.3".to_string(),
                notes: notes.clone(),
            }
        );
        assert_eq!(
            decide_version_notice(Some("1.1.2"), "1.1.3", None, Lang::Ja),
            VersionNotice::Toast {
                message: "Shiori を v1.1.3 に更新しました".to_string(),
            }
        );
        assert_eq!(
            decide_version_notice(Some("1.1.2"), "1.1.3", Some(&[]), Lang::Ja),
            VersionNotice::Toast {
                message: "Shiori を v1.1.3 に更新しました".to_string(),
            }
        );
        assert_eq!(
            decide_version_notice(Some("1.1.2"), "1.1.3", None, Lang::En),
            VersionNotice::Toast {
                message: "Shiori updated to v1.1.3".to_string(),
            }
        );
    }
}
