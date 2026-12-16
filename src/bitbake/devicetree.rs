//! Device tree sources, compiled by `timber-core` (which follows `cpp` and `dtc`), with the
//! files a build would open: read when they are asked for, through the caller's function.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use timber_core::vfs::Vfs;

/// Where a file really is, and what it holds.
type Found = (PathBuf, Vec<u8>);

/// Opens an absolute path.
pub type Open<'a> = &'a dyn Fn(&Path) -> Option<(PathBuf, Vec<u8>)>;

/// The files of a build. The compiler's names for them have no `/` in front.
pub struct Sources<'a> {
    open: Open<'a>,
    read: RefCell<HashMap<String, Option<Found>>>,
}

impl<'a> Sources<'a> {
    pub fn new(open: Open<'a>) -> Self {
        Sources {
            open,
            read: RefCell::default(),
        }
    }

    /// The compiler's name of a file or directory.
    pub fn name(p: &Path) -> String {
        timber_core::vfs::normalize(&p.display().to_string())
    }

    fn with<T>(&self, name: &str, f: impl FnOnce(&Found) -> T) -> Option<T> {
        if let Some(known) = self.read.borrow().get(name) {
            return known.as_ref().map(f);
        }
        let found = (self.open)(&Path::new("/").join(name));
        let out = found.as_ref().map(f);
        self.read.borrow_mut().insert(name.to_string(), found);
        out
    }

    /// Where the file the compiler calls `name` is.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        self.with(name, |(p, _)| p.clone())
    }

    pub fn text(&self, name: &str) -> Option<String> {
        self.with(name, |(_, b)| String::from_utf8_lossy(b).into_owned())
    }
}

impl Vfs for Sources<'_> {
    fn read(&self, name: &str) -> Option<Cow<'_, [u8]>> {
        self.with(name, |(_, b)| Cow::Owned(b.clone()))
    }

    fn exists(&self, name: &str) -> bool {
        self.with(name, |_| ()).is_some()
    }

    /// Not known: only what a build asks for is read.
    fn paths(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(std::iter::empty())
    }
}
