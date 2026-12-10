//! File roles in a multi-file dataset: inference and routing.
//!
//! Each source (read) or sink (write) carries roles, given explicitly or
//! inferred from its name. Only `data` and `overview:N` route a file; every
//! other role is carried but routes nothing. The rules are the same in both
//! directions.

use std::collections::BTreeSet;
use std::path::Path;

use crate::error::CodecError;
use crate::role::{Role, Routing};

/// The roles of one file, and where they came from.
#[derive(Debug)]
pub(crate) struct FileRoles {
    roles: Vec<Role>,
    /// The roles were inferred from the file's name, not given.
    inferred: bool,
    name: Option<String>,
}

impl FileRoles {
    /// The roles of file `idx` of `count`: `explicit` when given, otherwise
    /// inferred from `name` ([`infer`]).
    ///
    /// # Errors
    ///
    /// `InvalidInput` for a nameless file without explicit roles in a dataset
    /// of more than one file: there is nothing to infer from.
    pub(crate) fn new(
        explicit: Option<Vec<Role>>,
        name: Option<String>,
        idx: usize,
        count: usize,
    ) -> Result<Self, CodecError> {
        if let Some(roles) = explicit {
            return Ok(Self {
                roles,
                inferred: false,
                name,
            });
        }
        let roles = match (&name, count) {
            (Some(n), _) => infer(n),
            (None, 1) => vec![Role::DATA],
            (None, _) => {
                return Err(CodecError::InvalidInput(format!(
                    "file at index {idx} has no name to infer its roles from; give \
                     its roles explicitly"
                )))
            }
        };
        Ok(Self {
            roles,
            inferred: true,
            name,
        })
    }

    /// How to name this file in an error message.
    pub(crate) fn describe(&self, idx: usize) -> String {
        match &self.name {
            Some(n) => format!("'{n}'"),
            None => format!("at index {idx}"),
        }
    }
}

/// The roles inferred from a file name: `[overview:N]` for an R-set suffix
/// `.rN` (N >= 1), otherwise `[data]`.
pub(crate) fn infer(name: &str) -> Vec<Role> {
    match rset_level(name) {
        Some(level) => vec![Role::overview(level)],
        None => vec![Role::DATA],
    }
}

/// `Some(N)` when the file name's last extension is an R-set suffix `rN`
/// with N a positive integer: `image.ntf.r1` → `Some(1)`. `.r0` (the base)
/// and `image.r1.ntf` give `None`.
fn rset_level(name: &str) -> Option<u32> {
    let file_name = Path::new(name).file_name()?.to_str()?;
    let (_, suffix) = file_name.rsplit_once('.')?;
    let digits = suffix.strip_prefix('r')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&n| n > 0)
}

/// Where each file goes: the base file, and the overview files by level.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Routes {
    pub(crate) base: usize,
    /// `(level, file index)`, in file order.
    pub(crate) overviews: Vec<(u32, usize)>,
}

impl Routes {
    /// Every file that routes somewhere, in file order.
    pub(crate) fn routed(&self) -> BTreeSet<usize> {
        let mut set: BTreeSet<usize> = self.overviews.iter().map(|&(_, i)| i).collect();
        set.insert(self.base);
        set
    }

    /// `InvalidInput` if one file is routed twice — as the base and an
    /// overview, or as two overview levels. A written file can hold only one
    /// image pyramid level.
    pub(crate) fn ensure_distinct(&self) -> Result<(), CodecError> {
        let mut seen = BTreeSet::from([self.base]);
        for &(_, idx) in &self.overviews {
            if !seen.insert(idx) {
                return Err(CodecError::InvalidInput(format!(
                    "Source at index {idx} cannot be used for two roles"
                )));
            }
        }
        Ok(())
    }
}

/// Route `files`.
///
/// - The file with role `data` is the base; at most one is allowed. With no
///   `data` file, the first file is the base.
/// - Each `overview:N` role routes its file as pyramid level N; two files at
///   one level are an error.
/// - A single file is always the base, whatever its roles; they are still
///   validated.
///
/// # Errors
///
/// `InvalidInput` for a malformed `overview:` role, a second `data` file, or
/// a repeated overview level.
pub(crate) fn route(files: &[FileRoles]) -> Result<Routes, CodecError> {
    let mut base: Option<usize> = None;
    let mut overviews: Vec<(u32, usize)> = Vec::new();
    let mut levels = BTreeSet::new();

    for (idx, file) in files.iter().enumerate() {
        for role in &file.roles {
            match role.routing().map_err(CodecError::from)? {
                Routing::Data => match base {
                    None => base = Some(idx),
                    Some(b) if b == idx => {}
                    Some(_) if file.inferred => {
                        return Err(CodecError::InvalidInput(format!(
                            "Additional path {} does not match R-set pattern '.rN' \
                             (where N is a positive integer)",
                            file.describe(idx)
                        )))
                    }
                    Some(_) => {
                        return Err(CodecError::InvalidInput(
                            "Multiple sources have role 'data'; only one base source \
                             is allowed"
                                .to_string(),
                        ))
                    }
                },
                Routing::Overview(level) => {
                    if !levels.insert(level) {
                        return Err(CodecError::InvalidInput(format!(
                            "more than one file has role 'overview:{level}'"
                        )));
                    }
                    overviews.push((level, idx));
                }
                Routing::Other => {}
            }
        }
    }

    if files.len() == 1 {
        overviews.clear();
    }
    Ok(Routes {
        base: base.unwrap_or(0),
        overviews,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    fn named(names: &[&str]) -> Vec<FileRoles> {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| FileRoles::new(None, Some(n.to_string()), i, names.len()).unwrap())
            .collect()
    }

    fn explicit(roles: &[&[&str]]) -> Vec<FileRoles> {
        roles
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let file_roles = r.iter().map(|s| Role::from(*s)).collect();
                FileRoles::new(Some(file_roles), None, i, roles.len()).unwrap()
            })
            .collect()
    }

    fn kind(e: CodecError) -> ErrorKind {
        crate::Error::from(e).kind()
    }

    #[test]
    fn rset_suffix_parsing() {
        assert_eq!(rset_level("image.ntf.r1"), Some(1));
        assert_eq!(rset_level("dir/image.ntf.r12"), Some(12));
        assert_eq!(rset_level("s3://bucket/key/image.ntf.r3"), Some(3));
        assert_eq!(rset_level("image.ntf.r0"), None);
        assert_eq!(rset_level("image.ntf"), None);
        assert_eq!(rset_level("image.r1.ntf"), None);
        assert_eq!(rset_level("image.ntf.rx"), None);
        assert_eq!(rset_level("image.ntf.r"), None);
        assert_eq!(rset_level("image.ntf.r+1"), None);
        assert_eq!(rset_level("image.ntf.r99999999999"), None);
    }

    #[test]
    fn inference_gives_overview_for_rset_suffix_else_data() {
        assert_eq!(infer("a.ntf.r2"), vec![Role::overview(2)]);
        assert_eq!(infer("a.ntf"), vec![Role::DATA]);
        assert_eq!(infer("a.ntf.r0"), vec![Role::DATA]);
    }

    #[test]
    fn nameless_single_file_is_data_but_a_second_needs_roles() {
        let one = FileRoles::new(None, None, 0, 1).unwrap();
        assert_eq!(one.roles, vec![Role::DATA]);
        let err = FileRoles::new(None, None, 1, 2).unwrap_err();
        assert_eq!(kind(err), ErrorKind::InvalidInput);
    }

    #[test]
    fn path_list_routes_by_suffix_in_any_order() {
        let routes = route(&named(&["img.ntf", "img.ntf.r3", "img.ntf.r1"])).unwrap();
        assert_eq!(
            routes,
            Routes {
                base: 0,
                overviews: vec![(3, 1), (1, 2)]
            }
        );
        // The base need not come first.
        let routes = route(&named(&["img.ntf.r1", "img.ntf"])).unwrap();
        assert_eq!(routes.base, 1);
        assert_eq!(routes.overviews, vec![(1, 0)]);
    }

    #[test]
    fn second_unsuffixed_path_is_the_rset_pattern_error() {
        let err = route(&named(&["a.ntf", "b.ntf"])).unwrap_err();
        let msg = err.to_string();
        assert_eq!(kind(err), ErrorKind::InvalidInput);
        assert!(
            msg.contains("R-set pattern") && msg.contains("'b.ntf'"),
            "{msg}"
        );
    }

    #[test]
    fn explicit_roles_route_and_validate() {
        let routes = route(&explicit(&[&["overview:1"], &["data"]])).unwrap();
        assert_eq!(routes.base, 1);
        assert_eq!(routes.overviews, vec![(1, 0)]);

        let err = route(&explicit(&[&["data"], &["data"]])).unwrap_err();
        assert!(err
            .to_string()
            .contains("Multiple sources have role 'data'"));

        let err = route(&explicit(&[&["data"], &["overview:abc"]])).unwrap_err();
        assert!(err.to_string().contains("Invalid overview level"), "{err}");

        let err = route(&explicit(&[&["data"], &["overview:0"]])).unwrap_err();
        assert!(err.to_string().contains("overview level must be positive"));

        let err = route(&explicit(&[&["data"], &["overview:2"], &["overview:2"]])).unwrap_err();
        assert_eq!(kind(err), ErrorKind::InvalidInput);
    }

    #[test]
    fn other_roles_route_nothing_and_first_file_is_default_base() {
        let routes = route(&explicit(&[&["data"], &["metadata"]])).unwrap();
        assert_eq!(routes.routed(), BTreeSet::from([0]));
        let routes = route(&explicit(&[&["thumbnail"], &["overview:1"]])).unwrap();
        assert_eq!(routes.base, 0);
        assert_eq!(routes.overviews, vec![(1, 1)]);
    }

    #[test]
    fn single_file_is_the_base_whatever_its_roles() {
        let routes = route(&explicit(&[&["overview:1"]])).unwrap();
        assert_eq!(
            routes,
            Routes {
                base: 0,
                overviews: vec![]
            }
        );
        assert!(route(&explicit(&[&["overview:x"]])).is_err());
    }

    #[test]
    fn distinctness_rejects_reused_files() {
        let routes = route(&explicit(&[&["overview:1"], &["overview:2"]])).unwrap();
        assert_eq!(routes.base, 0);
        let err = routes.ensure_distinct().unwrap_err();
        assert!(err.to_string().contains("cannot be used for two roles"));

        let routes = route(&explicit(&[&["data"], &["overview:1", "overview:2"]])).unwrap();
        assert!(routes.ensure_distinct().is_err());

        let routes = route(&explicit(&[&["data"], &["overview:1"]])).unwrap();
        routes.ensure_distinct().unwrap();
    }
}
