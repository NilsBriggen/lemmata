//! Submission profiles: what each venue (or a thesis office) cares about, and how hard.
//!
//! A profile is a set of defaults. `[preflight]` in `lemmata.toml` overrides single values
//! (see [`lemmata_project::PreflightConfig`]), and `--profile` on the command line overrides the
//! profile name.

use crate::{Error, report::Status};
use lemmata_project::PreflightConfig;
use serde::Serialize;
use std::fmt;
use std::str::FromStr;

/// The built-in profiles, as the names `--profile` and `lemmata.toml` accept.
pub const PROFILE_NAMES: &[&str] = &["arxiv", "ieee", "acm", "thesis", "generic"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileName {
    Arxiv,
    Ieee,
    Acm,
    Thesis,
    Generic,
}

impl ProfileName {
    pub const ALL: [ProfileName; 5] = [
        ProfileName::Arxiv,
        ProfileName::Ieee,
        ProfileName::Acm,
        ProfileName::Thesis,
        ProfileName::Generic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ProfileName::Arxiv => "arxiv",
            ProfileName::Ieee => "ieee",
            ProfileName::Acm => "acm",
            ProfileName::Thesis => "thesis",
            ProfileName::Generic => "generic",
        }
    }

    /// The profile's built-in values, before any `lemmata.toml` override.
    pub fn defaults(self) -> Profile {
        let base = Profile {
            name: self,
            max_pages: None,
            min_pages: None,
            max_words: None,
            min_words: None,
            todos: Level::Warn,
            overfull: Level::Warn,
            overfull_tolerance_pt: 1,
            unused_figures: Level::Warn,
            unused_bib: Level::Warn,
            bundle_hygiene: Level::Off,
        };
        match self {
            ProfileName::Generic => base,
            // arXiv has no page limit; what it rejects is a messy upload.
            ProfileName::Arxiv => Profile {
                bundle_hygiene: Level::Fail,
                ..base
            },
            // Conference papers: a hard page budget, no leftover notes, and in two narrow
            // columns every overfull box shows. The page counts are the common defaults
            // (IEEE conferences 6 to 8 pages, ACM sigconf 9 plus references): override them
            // with `max_pages` when your call for papers says otherwise.
            ProfileName::Ieee => Profile {
                max_pages: Some(8),
                todos: Level::Fail,
                overfull_tolerance_pt: 0,
                ..base
            },
            ProfileName::Acm => Profile {
                max_pages: Some(10),
                todos: Level::Fail,
                overfull_tolerance_pt: 0,
                ..base
            },
            ProfileName::Thesis => Profile {
                todos: Level::Fail,
                ..base
            },
        }
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProfileName {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let wanted = s.trim().to_ascii_lowercase();
        ProfileName::ALL
            .into_iter()
            .find(|p| p.as_str() == wanted)
            .ok_or_else(|| Error::UnknownProfile(s.trim().to_string()))
    }
}

/// How a check treats what it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The check does not run.
    Off,
    /// Findings are warnings.
    Warn,
    /// Findings fail the pre-flight.
    Fail,
}

impl Level {
    /// The status of a finding, or `None` when the check is off.
    pub fn status(self) -> Option<Status> {
        match self {
            Level::Off => None,
            Level::Warn => Some(Status::Warn),
            Level::Fail => Some(Status::Fail),
        }
    }
}

/// A profile with `lemmata.toml` overrides applied: what [`crate::run`] checks against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub name: ProfileName,
    pub max_pages: Option<u32>,
    pub min_pages: Option<u32>,
    pub max_words: Option<u32>,
    pub min_words: Option<u32>,
    pub todos: Level,
    pub overfull: Level,
    /// Overfull boxes of at most this many points are not reported.
    pub overfull_tolerance_pt: u32,
    pub unused_figures: Level,
    pub unused_bib: Level,
    /// Forbidden files and file names in an arXiv upload.
    pub bundle_hygiene: Level,
}

impl Profile {
    /// `name` (else the `[preflight]` profile, else `generic`) with the project's overrides.
    pub fn resolve(config: &PreflightConfig, name: Option<ProfileName>) -> Result<Profile, Error> {
        let name = match (name, config.profile.as_deref()) {
            (Some(n), _) => n,
            (None, Some(p)) => p.parse()?,
            (None, None) => ProfileName::Generic,
        };
        let mut p = name.defaults();
        p.max_pages = config.max_pages.or(p.max_pages);
        p.min_pages = config.min_pages.or(p.min_pages);
        p.max_words = config.max_words.or(p.max_words);
        p.min_words = config.min_words.or(p.min_words);
        p.overfull_tolerance_pt = config
            .overfull_tolerance_pt
            .unwrap_or(p.overfull_tolerance_pt);
        match config.allow_todos {
            // Still reported, never blocking.
            Some(true) => p.todos = Level::Warn,
            Some(false) => p.todos = Level::Fail,
            None => {}
        }
        match config.allow_unused_figures {
            Some(true) => p.unused_figures = Level::Off,
            Some(false) => p.unused_figures = Level::Fail,
            None => {}
        }
        match config.allow_unused_bib {
            Some(true) => p.unused_bib = Level::Off,
            Some(false) => p.unused_bib = Level::Fail,
            None => {}
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_parses_back_and_the_list_matches() {
        for name in ProfileName::ALL {
            assert_eq!(name.as_str().parse::<ProfileName>().unwrap(), name);
        }
        let listed: Vec<&str> = ProfileName::ALL.iter().map(|p| p.as_str()).collect();
        assert_eq!(listed, PROFILE_NAMES);
        assert_eq!(" IEEE ".parse::<ProfileName>().unwrap(), ProfileName::Ieee);
        let err = "nature".parse::<ProfileName>().unwrap_err().to_string();
        assert!(err.contains("nature") && err.contains("arxiv"), "{err}");
    }

    #[test]
    fn the_profiles_differ_where_their_venues_do() {
        let generic = ProfileName::Generic.defaults();
        assert_eq!(generic.max_pages, None);
        assert_eq!(generic.todos, Level::Warn);
        assert_eq!(generic.bundle_hygiene, Level::Off);

        assert_eq!(ProfileName::Arxiv.defaults().bundle_hygiene, Level::Fail);
        assert_eq!(ProfileName::Arxiv.defaults().max_pages, None);
        assert_eq!(ProfileName::Ieee.defaults().max_pages, Some(8));
        assert_eq!(ProfileName::Acm.defaults().max_pages, Some(10));
        for strict in [ProfileName::Ieee, ProfileName::Acm, ProfileName::Thesis] {
            assert_eq!(strict.defaults().todos, Level::Fail, "{strict}");
        }
        assert_eq!(ProfileName::Thesis.defaults().max_pages, None);
    }

    #[test]
    fn the_config_overrides_a_profile_and_the_flag_overrides_the_config() {
        let cfg = PreflightConfig {
            profile: Some("ieee".into()),
            max_pages: Some(6),
            allow_todos: Some(true),
            allow_unused_figures: Some(true),
            allow_unused_bib: Some(false),
            overfull_tolerance_pt: Some(3),
            min_words: Some(100),
            max_words: Some(5000),
            min_pages: Some(2),
        };
        let p = Profile::resolve(&cfg, None).unwrap();
        assert_eq!(p.name, ProfileName::Ieee);
        assert_eq!(p.max_pages, Some(6));
        assert_eq!(p.min_pages, Some(2));
        assert_eq!((p.min_words, p.max_words), (Some(100), Some(5000)));
        assert_eq!(p.todos, Level::Warn);
        assert_eq!(p.unused_figures, Level::Off);
        assert_eq!(p.unused_bib, Level::Fail);
        assert_eq!(p.overfull_tolerance_pt, 3);

        let p = Profile::resolve(&cfg, Some(ProfileName::Arxiv)).unwrap();
        assert_eq!(p.name, ProfileName::Arxiv);
        assert_eq!(
            p.max_pages,
            Some(6),
            "overrides still apply under --profile"
        );
        assert_eq!(p.bundle_hygiene, Level::Fail);
    }

    #[test]
    fn an_unknown_profile_in_the_config_is_an_error() {
        let cfg = PreflightConfig {
            profile: Some("nature".into()),
            ..PreflightConfig::default()
        };
        assert!(matches!(
            Profile::resolve(&cfg, None),
            Err(Error::UnknownProfile(p)) if p == "nature"
        ));
        // The flag wins, so a bad config value does not matter then.
        assert!(Profile::resolve(&cfg, Some(ProfileName::Acm)).is_ok());
    }
}
