//! Shell paths, parsed apart from any storage. This module only splits and
//! checks text; the file store resolves the steps against its own tree.
//! There are no links, so `..` always means the parent directory and the
//! root is its own parent. Names are case-sensitive ASCII.

/// Longest name of one file or directory.
pub const MAX_NAME: usize = 24;
/// Most levels of directories below the root.
pub const MAX_DEPTH: usize = 16;
/// Every absolute path printed by the file store must work as input,
/// including a file in the deepest directory, with all names full length.
pub const MAX_PATH: usize = (MAX_DEPTH + 1) * (MAX_NAME + 1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// `.`, the directory reached so far.
    Here,
    /// `..`, its parent.
    Up,
    Name(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Path<'a> {
    text: &'a str,
    /// Starts at the root instead of the current directory.
    pub absolute: bool,
    /// Ends with a slash, so the target must be a directory.
    pub directory: bool,
}

/// Check one file or directory name.
pub fn check_name(name: &str) -> Result<(), &'static str> {
    if matches!(name, "" | "." | "..")
        || name.len() > MAX_NAME
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Use 1-24 letters, digits, dots, dashes or underscores in a name.");
    }
    Ok(())
}

impl<'a> Path<'a> {
    /// Check every name up front, so resolving never meets a bad one.
    pub fn parse(text: &'a str) -> Result<Self, &'static str> {
        if text.is_empty() {
            return Err("Name a file or directory.");
        }
        if text.len() > MAX_PATH {
            return Err("Path too long.");
        }
        let path = Self {
            text,
            absolute: text.starts_with('/'),
            directory: text.ends_with('/'),
        };
        for step in path.steps() {
            if let Step::Name(name) = step {
                check_name(name)?;
            }
        }
        Ok(path)
    }

    /// The steps in order. Repeated and trailing slashes add none.
    pub fn steps(self) -> impl Iterator<Item = Step<'a>> + Clone {
        self.text
            .split('/')
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "." => Step::Here,
                ".." => Step::Up,
                name => Step::Name(name),
            })
    }

    /// Every step but the last, and the last if it names an entry. A new
    /// file or directory is created from these.
    pub fn split_last(self) -> Option<(impl Iterator<Item = Step<'a>>, &'a str)> {
        let count = self.steps().count();
        match self.steps().last()? {
            Step::Name(name) => Some((self.steps().take(count - 1), name)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use Step::*;
    use std::{vec, vec::Vec};

    fn steps(text: &str) -> Vec<Step<'_>> {
        Path::parse(text).unwrap().steps().collect()
    }

    #[test]
    fn absolute_relative_and_special_steps() {
        assert_eq!(steps("a"), [Name("a")]);
        assert_eq!(steps("/notes/2026"), [Name("notes"), Name("2026")]);
        assert_eq!(steps("../x/./y"), [Up, Name("x"), Here, Name("y")]);
        assert_eq!(steps("//a///b//"), [Name("a"), Name("b")]);
        assert_eq!(steps("/"), []);
        assert_eq!(steps("."), [Here]);
        assert_eq!(steps("..."), [Name("...")]);
        let p = Path::parse("/a/").unwrap();
        assert!(p.absolute && p.directory);
        let p = Path::parse("a/b").unwrap();
        assert!(!p.absolute && !p.directory);
    }

    #[test]
    fn invalid_paths_are_rejected() {
        let name = Err("Use 1-24 letters, digits, dots, dashes or underscores in a name.");
        for text in [
            "a b",
            "a/b c",
            "x/\u{e9}",
            "a\\b",
            "x/abcdefghijklmnopqrstuvwxy",
        ] {
            assert_eq!(Path::parse(text), name, "{text}");
        }
        assert_eq!(Path::parse(""), Err("Name a file or directory."));
        let long = "a/".repeat(MAX_PATH.div_ceil(2));
        assert_eq!(Path::parse(&long), Err("Path too long."));
        assert!(Path::parse(&long[..MAX_PATH]).is_ok());
        assert!(Path::parse("abcdefghijklmnopqrstuvwx").is_ok());
        assert_eq!(check_name("..").err(), name.err());
    }

    #[test]
    fn split_last_names_the_new_entry() {
        let split = |text| {
            let (parent, name) = Path::parse(text).unwrap().split_last()?;
            Some((parent.collect::<Vec<_>>(), name))
        };
        assert_eq!(split("a"), Some((vec![], "a")));
        assert_eq!(split("/x/../y/"), Some((vec![Name("x"), Up], "y")));
        assert_eq!(split("a/.."), None);
        assert_eq!(split("a/."), None);
        assert_eq!(split("/"), None);
    }
}
