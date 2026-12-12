//! Map conductor step IDs to the project commits reachable from its cursor, leaves and checkpoints.
use std::collections::{BTreeMap, BTreeSet};

use super::git::{Fail, Git};
use super::journal::parse_commit_message;
use crate::command::Author;
use crate::conductor::history::Snapshot;
use crate::history_tree::StepRecord;

pub struct SavedHistory {
    pub records: Vec<StepRecord<Snapshot>>,
    pub cursor: u64,
    pub checkpoints: BTreeMap<String, u64>,
}

#[derive(Default)]
pub(super) struct Catalog {
    nodes: BTreeMap<u64, Node>,
    pub before_images: BTreeSet<String>,
    pub cursor: Option<u64>,
    choices: BTreeMap<u64, u64>,
    checkpoints: BTreeMap<String, u64>,
}

struct Node {
    oid: String,
    parent: Option<u64>,
    children: usize,
    author: Author,
    label: String,
    rev: u64,
}

pub(super) const CHOICES: &str = "local/history.json";

impl Catalog {
    pub fn read(git: &Git, head: &str) -> Result<Self, Fail> {
        let tags = git.checkpoint_targets()?;
        let bytes = git.run(&[
            "log",
            "--first-parent",
            "--reverse",
            "--topo-order",
            "-z",
            "--format=%H%x00%P%x00%an%x00%ae%x00%B",
            "--glob=refs/kapellmeister/lines/*",
            "--glob=refs/tags/checkpoint/*",
            "--glob=refs/tags/checkpoints/*",
            head,
            "--",
        ])?;
        let log = std::str::from_utf8(&bytes).map_err(|why| why.to_string())?;
        let fields: Vec<_> = log.split_terminator('\0').collect();
        let (rows, remainder) = fields.as_chunks::<5>();
        if !remainder.is_empty() {
            return Err("Incomplete project history".to_owned().into());
        }
        let reserved: BTreeSet<u64> = rows
            .iter()
            .filter_map(|row| {
                let (body, id) = row[4].trim_end().rsplit_once("\nStep: ")?;
                parse_commit_message(body)?;
                id.parse().ok()
            })
            .collect();
        let mut next_legacy = 0u64;
        let mut ids = BTreeMap::new();
        let mut result = Self::default();
        let observed = git.run(&[
            "for-each-ref",
            "--format=%(refname:lstrip=3)",
            super::baseline::REFS,
        ])?;
        for name in observed.split(|&b| b == b'\n').filter(|s| !s.is_empty()) {
            result
                .before_images
                .insert(super::transaction::oid(name.to_vec())?);
        }
        for &[oid, parents, name, email, message] in rows {
            let oid = super::transaction::oid(oid.as_bytes().to_vec())?;
            let parent = parents
                .split_whitespace()
                .next()
                .map(|p| {
                    ids.get(p)
                        .copied()
                        .ok_or_else(|| "Missing parent in project history".to_owned())
                })
                .transpose()?;
            let (message, number) = match message.trim_end().rsplit_once("\nStep: ") {
                Some((msg, id)) if parse_commit_message(msg).is_some() => {
                    (msg, Some(id.parse::<u64>().map_err(|e| e.to_string())?))
                }
                _ => (message, None),
            };
            let id = if let Some(id) = number {
                id
            } else {
                while reserved.contains(&next_legacy) {
                    next_legacy = next_legacy
                        .checked_add(1)
                        .ok_or("Project step IDs exhausted".to_owned())?;
                }
                let id = next_legacy;
                next_legacy = next_legacy
                    .checked_add(1)
                    .ok_or("Project step IDs exhausted".to_owned())?;
                id
            };
            if result.nodes.contains_key(&id) || id >= u64::MAX - 1 {
                return Err("Invalid or duplicate project step ID".to_owned().into());
            }
            let (label, _, rev) = parse_commit_message(message).unwrap_or_else(|| {
                (
                    "Edited outside".to_owned(),
                    Vec::new(),
                    parent.map_or(0, |p| result.nodes[&p].rev.saturating_add(1)),
                )
            });
            let author = match email {
                "api@kapellmeister.invalid" => Author::Api,
                "osc@kapellmeister.invalid" => Author::Osc,
                "mcp@kapellmeister.invalid" => Author::Mcp,
                e if e.ends_with("@agents.kapellmeister.invalid") => Author::Agent(name.to_owned()),
                _ => Author::User,
            };
            ids.insert(oid.clone(), id);
            result.insert(id, parent, oid, author, label, rev);
        }
        result.cursor = Some(*ids.get(head).ok_or("Missing project cursor".to_owned())?);
        for (name, oid) in tags {
            let id = ids
                .get(&oid)
                .ok_or("Checkpoint outside project history".to_owned())?;
            result.checkpoints.insert(name, *id);
        }
        if let Some(bytes) = super::recovery::optional_bytes(&git.dir.join(CHOICES))? {
            let choices: BTreeMap<u64, u64> =
                serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            for (p, c) in choices {
                if result
                    .nodes
                    .get(&c)
                    .is_some_and(|node| node.parent == Some(p))
                {
                    result.choices.insert(p, c);
                }
            }
        }
        Ok(result)
    }

    pub fn insert(
        &mut self,
        id: u64,
        parent: Option<u64>,
        oid: String,
        author: Author,
        label: String,
        rev: u64,
    ) {
        if let Some(parent) = parent {
            self.nodes
                .get_mut(&parent)
                .expect("known history parent")
                .children += 1;
            self.choices.insert(parent, id);
        }
        self.nodes.insert(
            id,
            Node {
                oid,
                parent,
                children: 0,
                author,
                label,
                rev,
            },
        );
        self.cursor = Some(id);
    }

    pub fn oid(&self, id: u64) -> Result<&str, Fail> {
        self.nodes
            .get(&id)
            .map(|s| s.oid.as_str())
            .ok_or_else(|| format!("No durable snapshot for step {id}").into())
    }

    pub fn checkpoint(&mut self, name: String, id: u64) {
        self.checkpoints.insert(name, id);
    }

    pub fn leaf(&self, id: u64) -> bool {
        self.nodes.get(&id).is_some_and(|s| s.children == 0)
    }

    pub fn choices_at(&self, id: u64) -> BTreeMap<u64, u64> {
        let mut choices = self
            .choices
            .iter()
            .filter(|(p, _)| self.nodes[p].children > 1)
            .map(|(&p, &c)| (p, c))
            .collect::<BTreeMap<_, _>>();
        let mut child = id;
        while let Some(p) = self.nodes[&child].parent {
            if self.nodes[&p].children > 1 {
                choices.insert(p, child);
            }
            child = p;
        }
        choices
    }

    pub fn moved(&mut self, id: u64, choices: BTreeMap<u64, u64>) {
        self.choices.extend(choices);
        self.cursor = Some(id);
    }

    pub fn files(&self, git: &Git, id: u64) -> Result<super::folder::Files, Fail> {
        let oid = self.oid(id)?;
        let mut files = git.read_tree(oid)?;
        if self.before_images.contains(oid) {
            let reference = format!("{}/{oid}", super::baseline::REFS);
            let bytes = git.run(&["cat-file", "blob", &reference])?;
            files.insert(super::baseline::FILE.into(), bytes);
        }
        Ok(files)
    }

    pub fn snapshot(&self, git: &Git, id: u64) -> Result<Snapshot, Fail> {
        let content = super::folder::read(&self.files(git, id)?)?;
        Ok(Snapshot::new(content.project, content.states))
    }

    pub fn opened(&self, git: &Git) -> Result<Option<SavedHistory>, Fail> {
        let Some(cursor) = self.cursor else {
            return Ok(None);
        };
        let mut warm: BTreeSet<_> = self
            .nodes
            .keys()
            .rev()
            .take(crate::conductor::UNDO_DEPTH)
            .copied()
            .collect();
        warm.insert(cursor);
        if let Some((&root, _)) = self.nodes.iter().find(|(_, n)| n.parent.is_none()) {
            warm.insert(root);
        }
        let mut records = Vec::with_capacity(self.nodes.len());
        for (&id, n) in &self.nodes {
            let snapshot = if warm.contains(&id) && id != cursor {
                Some(self.snapshot(git, id)?)
            } else {
                None
            };
            records.push(StepRecord {
                id,
                parent: n.parent,
                author: n.author.clone(),
                label: n.label.clone(),
                rev: n.rev,
                last_child: self.choices.get(&id).copied(),
                snapshot,
            });
        }
        Ok(Some(SavedHistory {
            records,
            cursor,
            checkpoints: self.checkpoints.clone(),
        }))
    }
}
