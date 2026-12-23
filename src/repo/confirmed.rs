//! Proof that the person typed the project's name. What destroys a project's history takes one, so
//! no caller can forget to ask.

use super::{ProjectId, Repo, RepoError, Result};

/// One project someone confirmed by name. Made only by [`Repo::confirm`]; used up by the call it
/// allows.
#[derive(Debug, PartialEq, Eq)]
pub struct Confirmed(ProjectId);

impl Confirmed {
    pub fn project(&self) -> ProjectId {
        self.0
    }

    #[cfg(test)]
    pub fn for_test(project: ProjectId) -> Self {
        Self(project)
    }
}

impl Repo {
    /// Compares what was typed with the project's name, exactly; anything else is `Invalid`, saying
    /// `refusal`.
    pub fn confirm(
        &self,
        project: ProjectId,
        typed: Option<&str>,
        refusal: &str,
    ) -> Result<Confirmed> {
        if typed != Some(self.purge_project_name(project)?.as_str()) {
            return Err(RepoError::Invalid(refusal.to_owned()));
        }
        Ok(Confirmed(project))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_projects_own_name_typed_exactly_confirms_it() {
        let (_t, mut r) = crate::repo::testkit::repo();
        let album = r.create_project("album").unwrap();
        r.create_project("other").unwrap();
        for typed in [None, Some(""), Some("Album"), Some("album "), Some("other")] {
            let err = r.confirm(album, typed, "type the name").unwrap_err();
            assert!(
                matches!(&err, RepoError::Invalid(m) if m == "type the name"),
                "{typed:?}: {err}"
            );
        }
        let sure = r.confirm(album, Some("album"), "type the name").unwrap();
        assert_eq!(sure.project(), album);
        r.delete_project(sure).unwrap();
        assert!(matches!(
            r.confirm(album, Some("album"), "type the name"),
            Err(RepoError::NotFound(_))
        ));
    }
}
