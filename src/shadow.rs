//! A second copy of the workspace with some files changed ([`Shadow`]), for evaluating an
//! edit that has not been made, or another revision.
//!
//! The layers a change touches are copied to a temporary directory **under their own path**
//! (`/w/meta-mine` becomes `<tmp>/w/meta-mine`), the change is applied to the copy, and the
//! copy is discovered, indexed and evaluated like any workspace. So everything that depends
//! on which files exist (the `BBFILES` collection, new recipes and bbappends, `BBMASK`,
//! layer priorities, the choice of version, includes and classes) follows from the same code
//! as for the real files, which an in-memory overlay ([`crate::eval::Overlay`]) cannot give.
//! The other layers are read where they are. Nothing in the workspace is written.
//!
//! A path in a value of the copy (`FILE`, `THISDIR`, `LAYERDIR`) is the real path behind one
//! prefix, so [`Shadow::real`] maps a text back by removing that prefix.
//!
//! Limits: `conf/bblayers.conf` cannot be changed (the layers are those of the workspace), and
//! a file outside every layer that a copied layer reads by a relative path (`${LAYERDIR}/../x`,
//! `${COREBASE}/x`) is not in the copy.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::index::Index;
use crate::types::LineSpan;
use crate::workspace::{BUILD_LAYER, Workspace, layers, normalize};

/// Directories never copied: version control and build output.
const SKIP_DIRS: &[&str] = &[".git", "tmp", "sstate-cache", "downloads"];

/// What a file holds in the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    File(Vec<u8>),
    Symlink(PathBuf),
    /// The file does not exist.
    Absent,
}

/// The files that differ from the workspace, by absolute path.
pub type Edits = BTreeMap<PathBuf, Content>;

/// A changed copy of the workspace; its files are deleted on drop.
pub struct Shadow {
    pub ws: Workspace,
    pub index: Index,
    /// The canonical temporary directory, without a trailing `/`.
    prefix: String,
    _dir: tempfile::TempDir,
}

impl Shadow {
    /// Copies the layers (or the build directory's `conf/`) `edits` touches, applies them and
    /// indexes the result. A path outside every layer and the build directory is an error.
    pub fn new(cfg: &Config, ws: &Workspace, edits: &Edits) -> Result<Shadow> {
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        let mut build = false;
        for abs in edits.keys() {
            let loc = ws
                .loc_for(abs, LineSpan::line(1))
                .ok_or_else(|| Error::Confined { path: abs.clone() })?;
            match ws.layer(&loc.layer) {
                Some(l) => {
                    touched.insert(l.root.clone());
                }
                None if loc.path == Path::new("conf/bblayers.conf") => {
                    return Err(Error::Invalid {
                        msg: "a change of conf/bblayers.conf cannot be tried: the layers are those of the workspace".into(),
                    });
                }
                None if loc.layer == BUILD_LAYER => build = true,
                None => return Err(Error::Confined { path: abs.clone() }),
            }
        }
        // A layer inside a copied one is copied with it, so it must move with it.
        for l in &ws.layers {
            if touched.iter().any(|t| l.root.starts_with(t)) {
                touched.insert(l.root.clone());
            }
        }

        let dir = tempfile::Builder::new().prefix("souschef").tempdir()?;
        let top = fs::canonicalize(dir.path())?;
        let moved = |p: &Path| top.join(p.strip_prefix("/").unwrap_or(p));
        for root in &touched {
            // Copied already, as part of the layer around it.
            if !touched.iter().any(|t| t != root && root.starts_with(t)) {
                copy_tree(root, &moved(root), root, &top)?;
            }
        }
        let build_dir = match &ws.build_dir {
            Some(b) if build => {
                copy_tree(&b.join("conf"), &moved(&b.join("conf")), b, &top)?;
                Some(moved(b))
            }
            other => other.clone(),
        };
        for (abs, content) in edits {
            apply(&top, &moved(&normalize(abs)), content)?;
        }

        let mut roots = Vec::new();
        let mut originals = Vec::new();
        for l in &ws.layers {
            let root = if touched.contains(&l.root) {
                moved(&l.root)
            } else {
                l.root.clone()
            };
            // A layer the other revision does not have yet.
            if root.join("conf/layer.conf").is_file() {
                roots.push(root);
                originals.push(l);
            }
        }
        let seed = build_dir
            .as_deref()
            .map(layers::read_bblayers)
            .transpose()?;
        let (mut found, corenames) =
            layers::read_layer_confs_with_corenames(&roots, seed.as_ref())?;
        if found.len() != originals.len() {
            return Err(Error::Config {
                msg: "the layers of the changed copy do not match the workspace's".into(),
            });
        }
        for (l, o) in found.iter_mut().zip(&originals) {
            l.written = o.written.clone();
            if touched.contains(&o.root) && o.written != o.root {
                l.written = moved(&o.written);
                link_written(&l.written, &l.root)?;
            }
            l.name = o.name.clone();
            l.writable = o.writable;
        }
        let release = crate::release::detect(cfg.release.as_deref(), &corenames, &found)?;
        let shadow = Workspace {
            build_dir,
            layers: found,
            release,
            kas: ws.kas.clone(),
            build_host: ws.build_host.clone(),
            logged_host: ws.logged_host.clone(),
        };
        let mut index = Index::open_in(&top.join("cache"), &shadow)?;
        index.refresh(&shadow)?;
        Ok(Shadow {
            ws: shadow,
            index,
            prefix: top.to_string_lossy().into_owned(),
            _dir: dir,
        })
    }

    /// `text` with the paths of the copy written as the real ones.
    pub fn real(&self, text: &str) -> String {
        text.replace(&self.prefix, "")
    }
}

/// Makes `written`, a layer root as `BBLAYERS` writes it, lead to the copied `root`, so that a
/// path taken from a value names the copy on disk too.
fn link_written(written: &Path, root: &Path) -> Result<()> {
    // `a/b/../c` is only walked when `a/b` is there.
    let mut at = PathBuf::new();
    for c in written.components() {
        if c == Component::ParentDir {
            fs::create_dir_all(&at)?;
            at.pop();
        } else {
            at.push(c.as_os_str());
        }
    }
    if fs::symlink_metadata(&at).is_ok() {
        return Ok(());
    }
    if let Some(parent) = at.parent() {
        fs::create_dir_all(parent)?;
    }
    std::os::unix::fs::symlink(root, &at)?;
    Ok(())
}

/// Copies `from` to `to`. A symlink stays one: as written when it is relative and stays inside
/// `root` (the tree being copied), else pointing at the real target.
fn copy_tree(from: &Path, to: &Path, root: &Path, top: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let (src, dst) = (e.path(), to.join(e.file_name()));
        let ty = e.file_type()?;
        if ty.is_symlink() {
            let target = fs::read_link(&src)?;
            let real = normalize(&from.join(&target));
            let inside = real.starts_with(root);
            let target = match (target.is_absolute(), inside) {
                (false, true) => target,
                (true, true) => top.join(real.strip_prefix("/").unwrap_or(&real)),
                (_, false) => real,
            };
            std::os::unix::fs::symlink(target, &dst)?;
        } else if ty.is_dir() {
            let name = e.file_name();
            if SKIP_DIRS.iter().any(|s| name == *s) || src.join("conf/bblayers.conf").is_file() {
                continue;
            }
            copy_tree(&src, &dst, root, top)?;
        } else if ty.is_file() {
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Puts `content` at `to`, which is under `top`. A symlinked directory on the way could lead
/// back into the real files, so it is refused; a symlink at `to` itself is replaced.
fn apply(top: &Path, to: &Path, content: &Content) -> Result<()> {
    let outside = || Error::Confined {
        path: to.to_path_buf(),
    };
    let rel = to.strip_prefix(top).map_err(|_| outside())?;
    let mut at = top.to_path_buf();
    let parts: Vec<Component<'_>> = rel.components().collect();
    let Some((_, dirs)) = parts.split_last() else {
        return Err(outside());
    };
    for c in dirs {
        let Component::Normal(c) = c else {
            return Err(outside());
        };
        at.push(c);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() => {}
            // A file where this revision has a directory.
            Ok(m) if m.is_file() => {
                fs::remove_file(&at)?;
                fs::create_dir(&at)?;
            }
            Ok(_) => return Err(outside()),
            Err(_) if *content == Content::Absent => return Ok(()),
            Err(_) => fs::create_dir(&at)?,
        }
    }
    match fs::symlink_metadata(to) {
        Ok(m) if m.is_dir() => {
            if *content != Content::Absent {
                fs::remove_dir_all(to)?;
            }
        }
        Ok(_) => fs::remove_file(to)?,
        Err(_) => {}
    }
    match content {
        Content::File(bytes) => fs::write(to, bytes)?,
        Content::Symlink(target) => std::os::unix::fs::symlink(target, to)?,
        Content::Absent => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_change_never_leaves_the_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let top = tmp.path().join("top");
        fs::create_dir_all(real.join("d")).unwrap();
        fs::create_dir_all(&top).unwrap();
        fs::write(real.join("d/f"), "kept").unwrap();
        std::os::unix::fs::symlink(real.join("d"), top.join("link")).unwrap();
        std::os::unix::fs::symlink(real.join("d/f"), top.join("f")).unwrap();
        let new = Content::File(b"new".to_vec());
        assert!(apply(&top, &top.join("link/f"), &new).is_err());
        assert!(apply(&top, &top.join("../real/d/f"), &new).is_err());
        // The link itself is replaced, not written through.
        apply(&top, &top.join("f"), &new).unwrap();
        assert_eq!(fs::read_to_string(top.join("f")).unwrap(), "new");
        assert_eq!(fs::read_to_string(real.join("d/f")).unwrap(), "kept");
        apply(&top, &top.join("a/b/c"), &new).unwrap();
        apply(&top, &top.join("a/b/c"), &Content::Absent).unwrap();
        assert!(!top.join("a/b/c").exists());
    }
}
