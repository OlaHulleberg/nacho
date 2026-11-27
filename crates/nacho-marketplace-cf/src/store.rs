use nacho_contracts::marketplace::PluginPackage;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use worker::{SqlStorage, SqlStorageValue};

use crate::Failure;

const CREATE_PACKAGES: &str = "CREATE TABLE IF NOT EXISTS packages (id TEXT PRIMARY KEY, version TEXT NOT NULL, description TEXT NOT NULL, sha256 TEXT NOT NULL, download_url TEXT NOT NULL, provides_json TEXT NOT NULL, requires_json TEXT NOT NULL)";
const CREATE_BLOBS: &str =
    "CREATE TABLE IF NOT EXISTS wasm_blobs (pkg_key TEXT PRIMARY KEY, wasm_base64 TEXT NOT NULL)";
const SELECT_PACKAGES: &str = "SELECT id, version, description, sha256, download_url, provides_json, requires_json FROM packages ORDER BY id";
const SELECT_COUNT: &str = "SELECT COUNT(*) AS total FROM packages";
const UPSERT_PACKAGE: &str = "INSERT INTO packages (id, version, description, sha256, download_url, provides_json, requires_json) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET version = excluded.version, description = excluded.description, sha256 = excluded.sha256, download_url = excluded.download_url, provides_json = excluded.provides_json, requires_json = excluded.requires_json";
const UPSERT_BLOB: &str = "INSERT INTO wasm_blobs (pkg_key, wasm_base64) VALUES (?, ?) ON CONFLICT (pkg_key) DO UPDATE SET wasm_base64 = excluded.wasm_base64";
const SELECT_BLOB: &str = "SELECT wasm_base64 FROM wasm_blobs WHERE pkg_key = ? LIMIT 1";
const DELETE_PACKAGE: &str = "DELETE FROM packages WHERE id = ?";
const DELETE_BLOBS: &str = "DELETE FROM wasm_blobs WHERE substr(pkg_key, 1, ?) = ?";

pub struct Store {
    sql: SqlStorage,
}

#[derive(Deserialize)]
struct PackageRow {
    id: String,
    version: String,
    description: String,
    sha256: String,
    download_url: String,
    provides_json: String,
    requires_json: String,
}

#[derive(Deserialize)]
struct CountRow {
    total: i64,
}

#[derive(Deserialize)]
struct BlobRow {
    wasm_base64: String,
}

impl Store {
    pub fn new(sql: SqlStorage) -> Self {
        Self { sql }
    }

    fn exec(&self, query: &str, bindings: Vec<SqlStorageValue>) -> Result<(), Failure> {
        self.sql.exec(query, bindings)?;
        Ok(())
    }

    fn rows<T: DeserializeOwned>(
        &self,
        query: &str,
        bindings: Vec<SqlStorageValue>,
    ) -> Result<Vec<T>, Failure> {
        self.sql
            .exec(query, bindings)?
            .to_array()
            .map_err(Failure::from)
    }

    pub fn init(&self) -> Result<(), Failure> {
        self.exec(CREATE_PACKAGES, Vec::new())?;
        self.exec(CREATE_BLOBS, Vec::new())
    }

    pub fn count(&self) -> Result<i64, Failure> {
        let rows: Vec<CountRow> = self.rows(SELECT_COUNT, Vec::new())?;
        Ok(rows.first().map_or(0, |row| row.total))
    }

    pub fn list(&self) -> Result<Vec<PluginPackage>, Failure> {
        let rows: Vec<PackageRow> = self.rows(SELECT_PACKAGES, Vec::new())?;
        Ok(rows.into_iter().map(PackageRow::into_package).collect())
    }

    pub fn upsert(&self, package: &PluginPackage) -> Result<(), Failure> {
        let provides = encode_list(&package.provides)?;
        let requires = encode_list(&package.requires)?;
        self.exec(
            UPSERT_PACKAGE,
            vec![
                package.id.clone().into(),
                package.version.clone().into(),
                package.description.clone().into(),
                package.sha256.clone().into(),
                package.download_url.clone().into(),
                provides.into(),
                requires.into(),
            ],
        )
    }

    pub fn put_blob(&self, key: &str, wasm_base64: &str) -> Result<(), Failure> {
        self.exec(
            UPSERT_BLOB,
            vec![key.to_owned().into(), wasm_base64.to_owned().into()],
        )
    }

    pub fn blob(&self, key: &str) -> Result<Option<String>, Failure> {
        let rows: Vec<BlobRow> = self.rows(SELECT_BLOB, vec![key.to_owned().into()])?;
        Ok(rows.into_iter().next().map(|row| row.wasm_base64))
    }

    pub fn delete(&self, id: &str) -> Result<(), Failure> {
        self.exec(DELETE_PACKAGE, vec![id.to_owned().into()])?;
        let prefix = format!("{id}@");
        let length = prefix.chars().count() as i64;
        self.exec(DELETE_BLOBS, vec![length.into(), prefix.into()])
    }
}

impl PackageRow {
    fn into_package(self) -> PluginPackage {
        PluginPackage {
            id: self.id,
            version: self.version,
            description: self.description,
            sha256: self.sha256,
            download_url: self.download_url,
            provides: decode_list(&self.provides_json),
            requires: decode_list(&self.requires_json),
        }
    }
}

fn encode_list(values: &[String]) -> Result<String, Failure> {
    serde_json::to_string(values).map_err(|error| Failure::new(500, error.to_string()))
}

fn decode_list(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}
