//! Row ids as types of their own, so a user's id cannot stand where a project's belongs.
//! There is no way in from a plain number: an id comes from a row, or from [`Repo::user_id`].

use super::{Repo, Result};
use crate::identity::signin::HomeUser;
use crate::identity::PubKey;
use rusqlite::types::{FromSql, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension};
use serde::{Serialize, Serializer};
use std::fmt;

macro_rules! row_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(i64);

        impl $name {
            /// The row `conn` inserted last; call it straight after that insert.
            pub(super) fn last_inserted(conn: &Connection) -> Self {
                Self(conn.last_insert_rowid())
            }

            #[cfg(test)]
            pub fn for_test(id: i64) -> Self {
                Self(id)
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                self.0.to_sql()
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                i64::column_result(value).map(Self)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
                self.0.serialize(s)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

row_id! {
    /// An account on this node.
    UserId
}

row_id! {
    /// A project on this node. Other nodes know it by its uid.
    ProjectId
}

impl UserId {
    /// How other nodes know this account, when this node is its home.
    pub fn at_home(self) -> HomeUser {
        HomeUser::new(self.0)
    }
}

impl ToSql for HomeUser {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.get()))
    }
}

impl FromSql for HomeUser {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        i64::column_result(value).map(Self::new)
    }
}

impl ToSql for PubKey {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(&**self))
    }
}

impl FromSql for PubKey {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        String::column_result(value).map(Self::stored)
    }
}

impl Repo {
    /// The account a number from outside (a URL) names, if there is one.
    pub fn user_id(&self, number: i64) -> Result<Option<UserId>> {
        Ok(self
            .conn
            .query_row("SELECT id FROM users WHERE id = ?1", [number], |r| r.get(0))
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails to compile (two impls fit, so `_` is ambiguous) once `$t` implements `$from`.
    macro_rules! assert_not_impl {
        ($t:ty: $tr:path) => {
            const _: fn() = || {
                trait Ambiguous<A> {
                    fn check() {}
                }
                impl<T: ?Sized> Ambiguous<()> for T {}
                struct Implements;
                impl<T: ?Sized + $tr> Ambiguous<Implements> for T {}
                let _ = <$t as Ambiguous<_>>::check;
            };
        };
    }

    assert_not_impl!(UserId: From<i64>);
    assert_not_impl!(UserId: From<HomeUser>);
    assert_not_impl!(UserId: PartialEq<i64>);
    assert_not_impl!(HomeUser: From<UserId>);
    assert_not_impl!(PubKey: From<String>);
    assert_not_impl!(PubKey: From<&'static str>);
    assert_not_impl!(ProjectId: From<i64>);
    assert_not_impl!(ProjectId: From<UserId>);
    assert_not_impl!(UserId: From<ProjectId>);
    assert_not_impl!(ProjectId: PartialEq<UserId>);

    #[test]
    fn an_id_is_the_same_plain_number_in_json_text_and_sql() {
        let conn = Connection::open_in_memory().unwrap();
        let id = UserId::for_test(7);
        assert_eq!(serde_json::to_string(&id).unwrap(), "7");
        assert_eq!(id.to_string(), "7");
        let back: UserId = conn.query_row("SELECT ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(back, id);
        let home: HomeUser = conn
            .query_row("SELECT ?1", [id.at_home()], |r| r.get(0))
            .unwrap();
        assert_eq!(home, HomeUser::new(7));
        let project = ProjectId::for_test(7);
        assert_eq!(serde_json::to_string(&project).unwrap(), "7");
        let back: ProjectId = conn
            .query_row("SELECT ?1", [project], |r| r.get(0))
            .unwrap();
        assert_eq!(back, project);
    }

    #[test]
    fn a_number_from_outside_becomes_an_id_only_when_the_account_exists() {
        let (_t, mut r) = crate::repo::testkit::repo();
        let id = r
            .add_pending_user("ann", crate::repo::Role::Member)
            .unwrap();
        assert_eq!(r.user_id(id.0).unwrap(), Some(id));
        assert_eq!(r.user_id(id.0 + 1).unwrap(), None);
    }
}
