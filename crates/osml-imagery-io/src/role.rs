//! [`Role`]: the STAC-style purpose of an asset or a file in a dataset.
//!
//! The vocabulary is open: any string is a valid role. The constants are
//! compile-checked spellings of the roles the library interprets. Only
//! `overview:N` on a *file* is parsed, because it routes R-set files; see
//! [`Role::routing`].

use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;

use crate::error::{CodecError, Error};

const OVERVIEW_PREFIX: &str = "overview:";

/// The purpose of an asset or a file in a dataset.
///
/// Compares to and dereferences as `&str`. Constants allocate nothing; an
/// arbitrary role holds one `String`.
///
/// ```
/// use osml_imagery_io::Role;
///
/// assert_eq!(Role::DATA, "data");
/// assert_eq!(Role::overview(2).as_str(), "overview:2");
/// assert_eq!(Role::overview(2).level(), Some(2));
/// assert_eq!(Role::new("elevation").level(), None);
///
/// // APIs that take roles accept strings too.
/// let roles: Vec<Role> = ["data", "thumbnail"].into_iter().map(Role::from).collect();
/// assert_eq!(roles[1], Role::THUMBNAIL);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Role(Cow<'static, str>);

impl Role {
    /// The primary content of a dataset (`"data"`).
    pub const DATA: Role = Role(Cow::Borrowed("data"));
    /// A reduced-resolution copy (`"overview"`).
    pub const OVERVIEW: Role = Role(Cow::Borrowed("overview"));
    /// A small preview image (`"thumbnail"`).
    pub const THUMBNAIL: Role = Role(Cow::Borrowed("thumbnail"));
    /// A validity or transparency mask (`"mask"`).
    pub const MASK: Role = Role(Cow::Borrowed("mask"));
    /// Metadata content (`"metadata"`).
    pub const METADATA: Role = Role(Cow::Borrowed("metadata"));

    /// A role from any string. Never fails; `overview:N` is validated only
    /// where it routes a file, when [`OpenOptions::open`](crate::OpenOptions::open)
    /// or [`CreateOptions::create`](crate::CreateOptions::create) assigns it.
    pub fn new(s: impl Into<String>) -> Self {
        Role(Cow::Owned(s.into()))
    }

    /// The file role of R-set pyramid level `level` (`"overview:N"`).
    ///
    /// # Panics
    ///
    /// If `level` is 0; level 0 is the base image, whose file role is
    /// [`Role::DATA`].
    pub fn overview(level: u32) -> Self {
        assert!(level >= 1, "overview level must be >= 1 (0 is the base)");
        Role(Cow::Owned(format!("{OVERVIEW_PREFIX}{level}")))
    }

    /// The pyramid level of a well-formed `"overview:N"` role (`N >= 1`);
    /// `None` for any other role, including a malformed `overview:` suffix.
    pub fn level(&self) -> Option<u32> {
        match self.routing() {
            Ok(Routing::Overview(n)) => Some(n),
            _ => None,
        }
    }

    /// The role as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// How this role routes a file in a multi-file dataset.
    ///
    /// `overview:` followed by anything but a positive decimal integer is an
    /// `InvalidInput` error — the check open/create applies to file roles.
    pub(crate) fn routing(&self) -> Result<Routing, Error> {
        if *self == Role::DATA {
            return Ok(Routing::Data);
        }
        let Some(suffix) = self.0.strip_prefix(OVERVIEW_PREFIX) else {
            return Ok(Routing::Other);
        };
        let level = if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            suffix.parse::<u32>().ok()
        } else {
            None
        };
        match level {
            Some(0) => Err(CodecError::InvalidInput(format!(
                "Invalid role '{self}': overview level must be positive (0 is the base)"
            ))
            .into()),
            Some(n) => Ok(Routing::Overview(n)),
            None => Err(CodecError::InvalidInput(format!(
                "Invalid overview level in role '{self}': expected 'overview:N' with \
                 positive integer N"
            ))
            .into()),
        }
    }
}

/// How a file role routes a file in a multi-file dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Routing {
    /// The base file.
    Data,
    /// The R-set file at this pyramid level (`>= 1`).
    Overview(u32),
    /// Carried through, not routed.
    Other,
}

impl From<&str> for Role {
    fn from(s: &str) -> Self {
        Role::new(s)
    }
}

impl From<String> for Role {
    fn from(s: String) -> Self {
        Role::new(s)
    }
}

impl From<&Role> for Role {
    fn from(r: &Role) -> Self {
        r.clone()
    }
}

impl Deref for Role {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Role {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for Role {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&str> for Role {
    fn eq(&self, other: &&str) -> bool {
        &*self.0 == *other
    }
}

impl PartialEq<Role> for str {
    fn eq(&self, other: &Role) -> bool {
        self == &*other.0
    }
}

impl PartialEq<Role> for &str {
    fn eq(&self, other: &Role) -> bool {
        *self == &*other.0
    }
}

impl PartialEq<String> for Role {
    fn eq(&self, other: &String) -> bool {
        *self.0 == **other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use std::collections::HashSet;

    #[test]
    fn constants_spell_the_interpreted_roles() {
        assert_eq!(Role::DATA, "data");
        assert_eq!(Role::OVERVIEW, "overview");
        assert_eq!(Role::THUMBNAIL, "thumbnail");
        assert_eq!(Role::MASK, "mask");
        assert_eq!(Role::METADATA, "metadata");
        assert!(
            matches!(Role::DATA.0, Cow::Borrowed(_)),
            "constants allocate nothing"
        );
    }

    #[test]
    fn any_string_is_a_role() {
        for s in ["ingest:v2", "", "overview:abc", "overview:0", "DATA"] {
            let r = Role::new(s);
            assert_eq!(r, s);
            assert_eq!(r.as_str(), s);
        }
    }

    #[test]
    fn constant_equals_constructed_and_hashes_alike() {
        assert_eq!(Role::DATA, Role::from("data"));
        assert_eq!(Role::DATA, Role::from(String::from("data")));
        let set: HashSet<Role> = [Role::DATA, Role::new("data")].into_iter().collect();
        assert_eq!(set.len(), 1);
        assert_ne!(Role::DATA, Role::new("Data"), "roles are case-sensitive");
    }

    #[test]
    fn compares_and_derefs_as_str() {
        let r = Role::new("mask");
        assert!(r == "mask");
        assert!("mask" == r);
        assert!(*"mask" == r);
        let owned = String::from("mask");
        assert!(r == owned);
        assert!(r.starts_with("ma"), "Deref<Target = str>");
        let s: &str = r.as_ref();
        assert_eq!(s, "mask");
        assert_eq!(r.to_string(), "mask");
        assert_eq!(format!("{r}"), "mask");
    }

    #[test]
    fn into_role_accepts_strings_and_constants() {
        fn take<R: Into<Role>>(roles: impl IntoIterator<Item = R>) -> Vec<Role> {
            roles.into_iter().map(Into::into).collect()
        }
        assert_eq!(
            take(["data", "ingest:v2"]),
            vec![Role::DATA, Role::new("ingest:v2")]
        );
        assert_eq!(take([Role::DATA]), vec![Role::DATA]);
        assert_eq!(take(&[Role::MASK]), vec![Role::MASK]);
    }

    #[test]
    fn overview_constructor_and_level() {
        let r = Role::overview(3);
        assert_eq!(r, "overview:3");
        assert_eq!(r.level(), Some(3));
        assert_eq!(Role::new("overview:12").level(), Some(12));
        assert_eq!(Role::DATA.level(), None);
        assert_eq!(Role::OVERVIEW.level(), None, "bare 'overview' has no level");
        assert_eq!(Role::new("overview:0").level(), None);
        assert_eq!(Role::new("overview:x").level(), None);
    }

    #[test]
    #[should_panic(expected = "overview level must be >= 1")]
    fn overview_zero_panics() {
        let _ = Role::overview(0);
    }

    #[test]
    fn routing_parses_file_roles() {
        assert_eq!(Role::DATA.routing().unwrap(), Routing::Data);
        assert_eq!(Role::overview(1).routing().unwrap(), Routing::Overview(1));
        assert_eq!(
            Role::new("overview:007").routing().unwrap(),
            Routing::Overview(7)
        );
        for other in ["overview", "mask", "ingest:v2", "data:x", "Overview:1", ""] {
            assert_eq!(
                Role::new(other).routing().unwrap(),
                Routing::Other,
                "{other}"
            );
        }
    }

    #[test]
    fn routing_rejects_non_positive_integer_overview_suffixes() {
        for bad in [
            "overview:",
            "overview:0",
            "overview:00",
            "overview:-1",
            "overview:+1",
            "overview:1.5",
            "overview:abc",
            "overview: 1",
            "overview:1 ",
            "overview:99999999999",
        ] {
            let err = Role::new(bad).routing().unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{bad}");
            assert!(err.to_string().contains(bad), "{bad}: {err}");
        }
        assert!(Role::new("overview:0")
            .routing()
            .unwrap_err()
            .to_string()
            .contains("must be positive"));
    }
}
