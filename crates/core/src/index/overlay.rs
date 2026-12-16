//! The overlay: changes recorded since the build, saved with journal checkpoints and merged into
//! query results.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use nucleo::{Matcher, Utf32Str};

use super::persist::bad_format;
use super::search::{ExactMatch, Needle, char_mask, dir_pattern, name_pattern, split_query};
use super::{IndexHit, Overlay, Seen, rel_components};
use crate::index_query::{NameMatch, Query};

impl Overlay {
    /// Number of recorded paths (added plus removed).
    pub fn len(&self) -> usize {
        self.added.len() + self.removed.len()
    }

    /// No changes recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Current sequence number (taken when a rebuild starts, then passed to
    /// [`Overlay::prune_before`]).
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Reports the result of a background stat: still there (`Some`) or gone (`None`).
    pub fn record(&mut self, path: PathBuf, seen: Option<Seen>) {
        self.seq += 1;
        if let Some(seen) = seen {
            self.removed.remove(&path);
            self.added.insert(path, (seen, self.seq));
        } else {
            self.added.remove(&path);
            self.removed.insert(path, self.seq);
        }
    }

    /// Folders changes were recorded in, and recorded folders themselves: an incremental rewalk
    /// lists these again whatever their times say (the times came from separate looks at the
    /// server and may not match a listing's).
    pub fn folders_touched(&self) -> Vec<PathBuf> {
        let mut out: HashSet<&Path> = HashSet::new();
        for (path, (seen, _)) in &self.added {
            out.extend(path.parent());
            if seen.is_dir {
                out.insert(path);
            }
        }
        for path in self.removed.keys() {
            out.extend(path.parent());
        }
        out.into_iter().map(Path::to_path_buf).collect()
    }

    /// Names recorded as added directly inside each of `dirs`. One pass over the records
    /// whatever the number of folders: after a large install both run in the tens of thousands.
    #[must_use]
    pub fn added_names_in<'a>(&self, dirs: &'a [PathBuf]) -> HashMap<&'a Path, Vec<String>> {
        let wanted: HashSet<&'a Path> = dirs.iter().map(PathBuf::as_path).collect();
        let mut out: HashMap<&'a Path, Vec<String>> = HashMap::new();
        for path in self.added.keys() {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            if let Some(&dir) = wanted.get(parent) {
                out.entry(dir)
                    .or_default()
                    .push(name.to_string_lossy().into_owned());
            }
        }
        out
    }

    /// Drops records before `seq` (the new index includes them).
    pub fn prune_before(&mut self, seq: u64) {
        self.prune_before_outside(seq, &[]);
    }

    /// [`Self::prune_before`], keeping every record below `roots`: the new index has those from
    /// the one before it, without the changes since.
    pub fn prune_before_outside(&mut self, seq: u64, roots: &[PathBuf]) {
        let kept = |path: &Path| roots.iter().any(|root| path.starts_with(root));
        self.added.retain(|p, (_, s)| *s > seq || kept(p));
        self.removed.retain(|p, s| *s > seq || kept(p));
        self.shrink();
    }

    /// Paths recorded as gone.
    pub fn removed_count(&self) -> usize {
        self.removed.len()
    }

    /// Removal records that change nothing if the index doesn't have their path: all but those
    /// of folders that hold an added path (a folder made after the index and removed again
    /// still hides what was recorded inside it).
    pub fn removed_hiding_nothing_added(&self) -> Vec<PathBuf> {
        let mut holding: HashSet<String> = HashSet::new();
        for path in self.added.keys() {
            let mut up = path.parent();
            while let Some(dir) = up {
                if !holding.insert(crate::path::key(dir)) {
                    break;
                }
                up = dir.parent();
            }
        }
        self.removed
            .keys()
            .filter(|p| !holding.contains(&crate::path::key(p)))
            .cloned()
            .collect()
    }

    /// Drops the removal records of `paths`, which the index doesn't have.
    pub fn forget_removed(&mut self, paths: &[PathBuf]) {
        for path in paths {
            self.removed.remove(path);
        }
        self.removed.shrink_to_fit();
    }

    /// Gives back the room of pruned records: up to 100,000 of them pile up between merges,
    /// and a map keeps its size when emptied.
    fn shrink(&mut self) {
        self.added.shrink_to_fit();
        self.removed.shrink_to_fit();
    }

    /// After [`Index::merged`]: drops records up to `seq` except `keep` (the ones it couldn't
    /// place).
    ///
    /// [`Index::merged`]: super::Index::merged
    pub fn prune_merged(&mut self, seq: u64, keep: &[PathBuf]) {
        let keep: HashSet<&PathBuf> = keep.iter().collect();
        self.added.retain(|p, (_, s)| *s > seq || keep.contains(p));
        self.removed.retain(|_, s| *s > seq);
        self.shrink();
    }

    /// Saves to a small file (for journal checkpoints, see index_service): added paths with their
    /// info, and removed paths.
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let path_bytes = |p: &Path| p.to_string_lossy().into_owned().into_bytes();
        w.write_all(
            &u32::try_from(self.added.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for (path, (seen, _)) in &self.added {
            let bytes = path_bytes(path);
            w.write_all(
                &u32::try_from(bytes.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.write_all(&bytes)?;
            // Hidden in the low bit, cloud placeholder in the next, the attribute byte above.
            let attrs = u8::from(seen.hidden) | (u8::from(seen.cloud) << 1) | (seen.attrs << 2);
            w.write_all(&[u8::from(seen.is_dir), attrs])?;
            w.write_all(&seen.size.to_le_bytes())?;
            w.write_all(&seen.modified.to_le_bytes())?;
        }
        w.write_all(
            &u32::try_from(self.removed.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for path in self.removed.keys() {
            let bytes = path_bytes(path);
            w.write_all(
                &u32::try_from(bytes.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.write_all(&bytes)?;
        }
        Ok(())
    }

    /// Reads what [`Overlay::write_to`] saved (sequence numbers are reassigned).
    pub fn read_from(r: &mut impl Read) -> io::Result<Self> {
        fn u32_of(r: &mut impl Read) -> io::Result<usize> {
            let mut b = [0u8; 4];
            r.read_exact(&mut b)?;
            Ok(u32::from_le_bytes(b) as usize)
        }
        fn u64_of(r: &mut impl Read) -> io::Result<u64> {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            Ok(u64::from_le_bytes(b))
        }
        fn path_of(r: &mut impl Read) -> io::Result<PathBuf> {
            let len = u32_of(r)?;
            if len > 64 * 1024 {
                return Err(bad_format());
            }
            let mut b = vec![0u8; len];
            r.read_exact(&mut b)?;
            Ok(PathBuf::from(
                String::from_utf8(b).map_err(|_not_utf8| bad_format())?,
            ))
        }
        let mut overlay = Self::default();
        for _ in 0..u32_of(r)? {
            let path = path_of(r)?;
            let mut flags = [0u8; 2];
            r.read_exact(&mut flags)?;
            let seen = Seen {
                is_dir: flags[0] != 0,
                hidden: flags[1] & 1 != 0,
                cloud: flags[1] & 2 != 0,
                attrs: flags[1] >> 2,
                size: u64_of(r)?,
                modified: u64_of(r)?,
            };
            overlay.record(path, Some(seen));
        }
        for _ in 0..u32_of(r)? {
            let path = path_of(r)?;
            overlay.record(path, None);
        }
        Ok(overlay)
    }

    pub(super) fn is_removed(&self, path: &Path) -> bool {
        !self.removed.is_empty() && path.ancestors().any(|p| self.removed.contains_key(p))
    }

    /// The records at or below `dir` (copied, so a long size pass doesn't hold the overlay's
    /// lock).
    #[must_use]
    pub fn under(&self, dir: &Path) -> Self {
        let removed_above = dir
            .ancestors()
            .filter_map(|p| self.removed.get_key_value(p))
            .map(|(p, s)| (p.clone(), *s));
        Self {
            added: self
                .added
                .iter()
                .filter(|(p, _)| rel_components(p, dir).is_some())
                .map(|(p, v)| (p.clone(), *v))
                .collect(),
            removed: self
                .removed
                .iter()
                .filter(|(p, _)| rel_components(p, dir).is_some())
                .map(|(p, s)| (p.clone(), *s))
                .chain(removed_above)
                .collect(),
            seq: self.seq,
        }
    }

    /// Merges index results with added paths, dropping removed and duplicate ones. Modified
    /// items get the new size and time.
    pub fn apply(
        &self,
        hits: Vec<IndexHit>,
        query: &Query,
        limit: usize,
        show_hidden: bool,
    ) -> Vec<IndexHit> {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut out: Vec<IndexHit> = hits
            .into_iter()
            .filter(|h| {
                !self.is_removed(&h.path)
                    && !self.added.contains_key(&h.path)
                    && seen.insert(h.path.clone())
            })
            .collect();
        let (dir_part, name_part) = split_query(query.text.trim());
        if self.added.is_empty()
            || (name_part.is_empty() && (!query.has_filters() || query.names == NameMatch::Similar))
        {
            out.truncate(limit);
            return out;
        }
        let pattern = (!name_part.is_empty()).then(|| name_pattern(name_part, query.names));
        let dir_pattern = dir_part.map(|d| dir_pattern(d, query.names));
        let exact = ExactMatch::of(dir_part, name_part, query.names);
        let needle = (!name_part.is_empty()).then(|| Needle::new(name_part));
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        let mut fresh = Vec::new();
        // This runs under the overlay lock on every keystroke, over up to 100,000 records: the
        // cheap checks reject first, and match positions are found only for names that pass.
        for (path, (info, _)) in &self.added {
            if (!show_hidden && info.hidden) || seen.contains(path) {
                continue;
            }
            // Borrowed unless the name isn't valid Unicode.
            let name = path.file_name().map_or_default(|n| n.to_string_lossy());
            // Char mask, as in the index's scan: a name missing a letter the query needs can't
            // match.
            if needle.is_some_and(|needle| !needle.may_match(char_mask(&name))) {
                continue;
            }
            let modified = i64::try_from(info.modified).unwrap_or(i64::MAX);
            if !query.accepts(&name, info.is_dir, info.size, modified) {
                continue;
            }
            // `score` gives the same score as `indices`; the positions are only needed for the
            // names that pass every check below.
            let score = match &pattern {
                Some(p) => match crate::pinyin::name_score(p, &name, &mut matcher, &mut buf) {
                    Some(score) => score,
                    None => continue,
                },
                None => u32::try_from(info.modified).unwrap_or(u32::MAX),
            };
            if let Some(dp) = &dir_pattern {
                let parent = path
                    .parent()
                    .map_or_default(|p| p.to_string_lossy().into_owned());
                if dp
                    .score(Utf32Str::new(&parent, &mut buf), &mut matcher)
                    .is_none()
                {
                    continue;
                }
            }
            if let Some(exact) = &exact
                && exact.matches(
                    &name,
                    || {
                        path.parent()
                            .map_or_default(|p| p.to_string_lossy().into_owned())
                    },
                    &mut matcher,
                    &mut buf,
                )
            {
                continue;
            }
            // Inside a folder removed since (a folder made after the build, removed with what
            // it held).
            if self.is_removed(path) {
                continue;
            }
            indices.clear();
            if let Some(p) = &pattern {
                crate::pinyin::name_indices(p, &name, &mut matcher, &mut buf, &mut indices);
            }
            fresh.push((
                name.len(),
                IndexHit {
                    highlights: crate::filter::char_ranges_to_bytes(&name, &mut indices),
                    path: path.clone(),
                    is_dir: info.is_dir,
                    size: info.size,
                    modified: (info.modified != 0)
                        .then(|| UNIX_EPOCH + Duration::from_secs(info.modified)),
                    score,
                    cloud: info.cloud,
                    attrs: info.attrs,
                },
            ));
        }
        // `added` iterates in no fixed order. Break ties the way the index does (shorter name
        // first), then by path, so equal scores keep one order and the same ones survive the limit.
        fresh.sort_unstable_by(|(a_len, a), (b_len, b)| {
            b.score
                .cmp(&a.score)
                .then(a_len.cmp(b_len))
                .then_with(|| a.path.cmp(&b.path))
        });
        out.extend(fresh.into_iter().map(|(_, hit)| hit));
        // Stable: at equal scores, index hits keep their order ahead of the added ones.
        out.sort_by_key(|h| Reverse(h.score));
        out.truncate(limit);
        out
    }
}
