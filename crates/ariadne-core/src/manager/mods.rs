use std::io;

use ariadne_games::location::InstalledGame;
use ariadne_vfs::{
    layer::{Priority, Provider},
    tree::{
        VirtualTree,
        link::{self, LinkFlags},
        relink,
    },
    vfs::SharedDiskEntry,
};
use camino::Utf8PathBuf;
use chrono::{DateTime, Utc};
use indexmap::{IndexMap, IndexSet};

use serde::{Deserialize, Serialize};

use std::hash::Hash;

use tokio::sync::OnceCell;
use versions::Versioning;
use xid::Id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModId(xid::Id);

impl Serialize for ModId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'a> Deserialize<'a> for ModId {
    fn deserialize<D: serde::Deserializer<'a>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map(Self).map_err(serde::de::Error::custom)
    }
}

impl Provider for ModId {}

impl ModId {
    pub fn new() -> Self {
        Self(xid::new())
    }

    pub fn from_bytes_unchecked(bytes: &[u8]) -> Self {
        Self(Id::from_bytes(bytes).unwrap())
    }

    pub fn as_bytes(&self) -> &[u8; 12] {
        self.0.as_bytes()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModContainer {
    pub id: ModId,
    pub name: String,
    pub dir: Utf8PathBuf,
    pub target: String,
    #[serde(skip)]
    pub content: OnceCell<VirtualTree<ModId, SharedDiskEntry>>,
    pub install_date: DateTime<Utc>,
    pub install_file: String,
    pub install_version: Option<Versioning>,
    pub remote_version: Option<Versioning>,
}

impl ModContainer {
    pub async fn content(&self) -> io::Result<&VirtualTree<ModId, SharedDiskEntry>> {
        self.content
            .get_or_try_init(|| {
                let (dir, provider, priority) = (self.dir.clone(), self.id, Priority::default());
                async move {
                    let tree = tokio::task::spawn_blocking(move || {
                        let mut tree = VirtualTree::new();
                        link::link_dir(
                            &mut tree,
                            &dir,
                            "",
                            LinkFlags::RECURSIVE,
                            provider,
                            priority,
                        )?;
                        Ok::<_, io::Error>(tree)
                    })
                    .await??;
                    Ok(tree)
                }
            })
            .await
    }

    pub fn content_if_built(&self) -> Option<&VirtualTree<ModId, SharedDiskEntry>> {
        self.content.get()
    }

    pub fn invalidate_content(&mut self) -> Option<VirtualTree<ModId, SharedDiskEntry>> {
        self.content.take()
    }

    pub async fn sync(&mut self) -> io::Result<()> {
        self.invalidate_content();

        Ok(())
    }

    pub async fn resync(
        &mut self,
        global_tree: &mut VirtualTree<ModId, SharedDiskEntry>,
        priority: Priority,
    ) -> io::Result<()> {
        let priority = priority.clone();
        if let Some(old_content) = self.invalidate_content() {
            relink::cut_out(global_tree, &old_content, self.id, priority.clone());
        };
        relink::fold_in(global_tree, self.content().await?, self.id, priority);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq, Hash)]
pub enum Entry {
    Content {
        id: ModId,
        enabled: bool,
        priority: Priority,
    },
    Group {
        name: String,
        color: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct List {
    pub registry: IndexSet<ModId>,
    pub order: Vec<Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Instance {
    pub name: Box<str>,
    pub game: InstalledGame,
    pub profiles: IndexMap<String, List>,
    pub active_profile: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InstanceManager {
    pub instances: IndexMap<String, Instance>,
    pub active_instance: String,
}

impl List {
    // todo? assign prios and stuff
}
