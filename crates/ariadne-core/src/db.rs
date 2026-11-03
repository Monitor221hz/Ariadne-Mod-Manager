use cbor4ii::serde::{DecodeError, EncodeError};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition, TypeName};
use serde::{Deserialize, Serialize};
use std::{borrow::Borrow, collections::TryReserveError, convert::Infallible};
use thiserror::Error;

use crate::manager::mods::{Instance, ModContainer, ModId};

const MOD_TABLE: TableDefinition<ModId, &[u8]> = TableDefinition::new("mods");
const INSTANCE_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("instances");
const META_TABLE: TableDefinition<&str, &str> = TableDefinition::new("meta");
const ACTIVE_INSTANCE: &str = "active_instance";

impl redb::Key for ModId {
    fn compare(data1: &[u8], data2: &[u8]) -> std::cmp::Ordering {
        data1.cmp(data2)
    }
}

impl redb::Value for ModId {
    type SelfType<'a> = ModId;

    type AsBytes<'a> = &'a [u8];

    fn fixed_width() -> Option<usize> {
        Some(size_of::<ModId>())
    }

    fn from_bytes<'a>(data: &'a [u8]) -> Self::SelfType<'a>
    where
        Self: 'a,
    {
        ModId::from_bytes_unchecked(data)
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a>
    where
        Self: 'b,
    {
        value.as_bytes()
    }

    fn type_name() -> redb::TypeName {
        TypeName::new("ariadne_ModId")
    }
}

pub struct BlobDatabase {
    db: Database,
}

#[derive(Debug, Error)]
pub enum DatabaseError {
    #[error("database: {0}")]
    Database(#[from] redb::DatabaseError),
    #[error("transaction: {0}")]
    Transaction(#[from] redb::TransactionError),
    #[error("table: {0}")]
    Table(#[from] redb::TableError),
    #[error("cbor encode: {0}")]
    CborEncode(#[from] EncodeError<TryReserveError>),
    #[error("cbor decode: {0}")]
    CborDecode(#[from] DecodeError<Infallible>),
    #[error("storage: {0}")]
    Storage(#[from] redb::StorageError),
    #[error("commit: {0}")]
    Commit(#[from] redb::CommitError),
}

fn encode<T: Serialize>(obj: &T) -> Result<Vec<u8>, EncodeError<TryReserveError>> {
    cbor4ii::serde::to_vec(Vec::new(), obj)
}

fn decode<T: for<'a> Deserialize<'a>>(data: &[u8]) -> Result<T, DecodeError<Infallible>> {
    cbor4ii::serde::from_slice(&data)
}

impl BlobDatabase {
    pub fn create(path: impl AsRef<std::path::Path>) -> Result<Self, DatabaseError> {
        Self::init(Database::create(path)?)
    }

    pub fn in_memory() -> Self {
        let db = Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .unwrap();
        Self::init(db).unwrap()
    }

    fn init(db: Database) -> Result<Self, DatabaseError> {
        let write_txn = db.begin_write()?;
        write_txn.open_table(MOD_TABLE)?;
        write_txn.open_table(INSTANCE_TABLE)?;
        write_txn.open_table(META_TABLE)?;
        write_txn.commit()?;
        Ok(Self { db })
    }

    pub fn list_instances(&self) -> Result<Vec<Instance>, DatabaseError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(INSTANCE_TABLE)?;
        let instances: Vec<Instance> = table
            .iter()?
            .filter_map(|r| {
                let r = r.ok()?;
                let inst: Instance = decode(r.1.value()).ok()?;
                Some(inst)
            })
            .collect();
        Ok(instances)
    } // todo: consider just straight up storing instancemanager instead?

    pub fn get_active_instance(&self) -> Result<Option<String>, DatabaseError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(META_TABLE)?;
        let Some(result) = table.get(ACTIVE_INSTANCE)? else {
            return Ok(None);
        };
        Ok(Some(result.value().into()))
    }

    pub fn set_active_instance(&self, name: &str) -> Result<(), DatabaseError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(META_TABLE)?;
            table.insert(ACTIVE_INSTANCE, name)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    fn insert<'a, K, T>(
        &self,
        table: TableDefinition<K, &[u8]>,
        key: impl Borrow<K::SelfType<'a>>,
        obj: &T,
    ) -> Result<Option<T>, DatabaseError>
    where
        K: redb::Key,
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let bytes = encode(obj)?;
        let write_txn = self.db.begin_write()?;
        let old = {
            let mut table = write_txn.open_table(table)?;
            match table.insert(key, bytes.as_slice())? {
                Some(guard) => Some(decode(guard.value())?),
                None => None,
            }
        };
        write_txn.commit()?;
        Ok(old)
    }

    fn get<'a, K, T>(
        &self,
        table: TableDefinition<K, &[u8]>,
        key: impl Borrow<K::SelfType<'a>>,
    ) -> Result<Option<T>, DatabaseError>
    where
        K: redb::Key,
        T: for<'de> Deserialize<'de>,
    {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(table)?;
        match table.get(key)? {
            Some(guard) => Ok(Some(decode(guard.value())?)),
            None => Ok(None),
        }
    }

    fn remove<'a, K, T>(
        &self,
        table: TableDefinition<K, &[u8]>,
        key: impl Borrow<K::SelfType<'a>>,
    ) -> Result<Option<T>, DatabaseError>
    where
        K: redb::Key,
        T: for<'de> Deserialize<'de>,
    {
        let write_txn = self.db.begin_write()?;
        let removed = {
            let mut table = write_txn.open_table(table)?;
            match table.remove(key)? {
                Some(guard) => Some(decode(guard.value())?),
                None => None,
            }
        };
        write_txn.commit()?;
        Ok(removed)
    }

    pub fn upsert_mod(
        &self,
        container: &ModContainer,
    ) -> Result<Option<ModContainer>, DatabaseError> {
        self.insert(MOD_TABLE, container.id, container)
    }

    pub fn get_mod(&self, key: ModId) -> Result<Option<ModContainer>, DatabaseError> {
        self.get(MOD_TABLE, key)
    }

    pub fn remove_mod(&self, key: ModId) -> Result<Option<ModContainer>, DatabaseError> {
        self.remove(MOD_TABLE, key)
    }

    pub fn upsert_instance(&self, instance: &Instance) -> Result<Option<Instance>, DatabaseError> {
        self.insert(INSTANCE_TABLE, instance.name.as_ref(), instance)
    }

    pub fn get_instance(&self, name: &str) -> Result<Option<Instance>, DatabaseError> {
        self.get(INSTANCE_TABLE, name)
    }

    pub fn remove_instance(&self, name: &str) -> Result<Option<Instance>, DatabaseError> {
        self.remove(INSTANCE_TABLE, name)
    }
}
