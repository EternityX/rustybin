use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use rand::{Rng, distributions::Alphanumeric};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlite::{Connection, State};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use thiserror::Error;

use crate::models::admin::{PasteFilterParams, PasteListItem};
use crate::security::constant_time_eq;

// Define the Paste struct
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Paste {
    pub id: String,
    pub data: String,
    pub language: String,
    pub created_at: DateTime<Utc>,
    pub encryption_version: u8,
    pub burn_after_read: bool,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_key: Option<String>, // Only returned on creation, never stored in plain text
}

// Data structure for creating a new paste
#[derive(Debug, Deserialize)]
pub struct CreatePasteData {
    pub data: String,
    pub language: String,
    #[serde(default)]
    pub burn_after_read: bool,
    #[serde(default)]
    pub expires_in_minutes: Option<u32>,
}

// Data structure for updating a paste
#[derive(Debug, Deserialize)]
pub struct UpdatePasteData {
    pub data: String,
    pub language: String,
    pub edit_key: String,
}

// Data structure for deleting a paste
#[derive(Debug, Deserialize)]
pub struct DeletePasteData {
    pub edit_key: String,
}

// Database error type
#[derive(Error, Debug)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] sqlite::Error),

    #[error("Client-side encryption required")]
    ClientEncryptionRequired,

    #[error("Character limit exceeded: {0} characters (maximum: {1})")]
    CharacterLimitExceeded(usize, usize),

    #[error("Expiration must be between 1 and {MAX_EXPIRES_IN_MINUTES} minutes")]
    InvalidExpiration,

    #[error("Language must be at most {MAX_LANGUAGE_LEN} printable ASCII characters")]
    InvalidLanguage,

    #[error("Invalid edit key")]
    InvalidEditKey,

    #[error("Paste not found")]
    PasteNotFound,

    #[error("Failed to generate unique ID after maximum retries")]
    IdGenerationFailed,
}

// Database struct
#[derive(Clone)]
pub struct Database {
    connection: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("connection", &"<SQLite Connection>")
            .finish()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DailyPasteStats {
    pub date: String,
    pub count: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DashboardStats {
    pub total_pastes: i64,
    pub pending_expiration: i64,
    pub unread_pastes: i64,
    pub total_size: i64,
    pub language_stats: std::collections::HashMap<String, i64>,
    pub pastes_over_time: Vec<DailyPasteStats>,
}

/// A stored record as returned to viewers.
struct StoredRecord {
    data: String,
    language: String,
    created_at: DateTime<Utc>,
    burn_after_read: bool,
    expires_at: Option<DateTime<Utc>>,
}

impl StoredRecord {
    fn into_paste(self, id: &str) -> Paste {
        Paste {
            id: id.to_string(),
            data: self.data,
            language: self.language,
            created_at: self.created_at,
            encryption_version: ENCRYPTION_VERSION_CLIENT,
            burn_after_read: self.burn_after_read,
            expires_at: self.expires_at,
            edit_key: None, // Never return edit key on get
        }
    }
}

/// Metadata of a record whose edit key has been verified.
struct EditableRecord {
    created_at: DateTime<Utc>,
    burn_after_read: bool,
    expires_at: Option<DateTime<Utc>>,
}

// Encryption version constants
const ENCRYPTION_VERSION_CLIENT: u8 = 1;

// Maximum size of the stored (encrypted, base64) paste data in bytes
pub(crate) const MAX_PASTE_CHARACTERS: usize = 2_000_000;

// Maximum retries for ID generation
const MAX_ID_GENERATION_RETRIES: u32 = 10;

// Base ID length
const BASE_ID_LENGTH: usize = 6;

// Maximum expiration time in minutes (1 week)
const MAX_EXPIRES_IN_MINUTES: u32 = 10080;

// Language is stored in plaintext and shown in the admin dashboard.
const MAX_LANGUAGE_LEN: usize = 32;

const RECORD_PASTE: &str = "paste";
const RECORD_WORKSPACE: &str = "workspace";

fn timestamp_to_datetime(ts: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(ts, 0).unwrap_or_else(Utc::now)
}

fn is_expired(expires_at: Option<i64>) -> bool {
    expires_at.is_some_and(|exp| Utc::now().timestamp() > exp)
}

impl Database {
    pub fn new() -> Self {
        let data_dir = PathBuf::from("data");
        fs::create_dir_all(&data_dir).expect("Failed to create data directory");
        Self::open(data_dir.join("pastes.db"))
    }

    pub fn open(path: impl AsRef<Path>) -> Self {
        let connection = Connection::open(path).expect("Failed to open database");

        // Enable foreign keys and WAL mode
        connection.execute("PRAGMA foreign_keys = ON;").expect("Failed to set foreign_keys pragma");
        connection.execute("PRAGMA journal_mode = WAL;").expect("Failed to set journal_mode pragma");
        // Overwrite deleted content so burned/expired ciphertext does not linger in free pages.
        connection.execute("PRAGMA secure_delete = ON;").expect("Failed to set secure_delete pragma");

        // Create tables if they don't exist (includes all columns)
        connection.execute("
            CREATE TABLE IF NOT EXISTS pastes (
                id TEXT PRIMARY KEY,
                data TEXT NOT NULL,
                language TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                encryption_version INTEGER NOT NULL DEFAULT 0,
                edit_key_hash TEXT,
                burn_after_read INTEGER NOT NULL DEFAULT 0,
                expires_at INTEGER
            );
        ").expect("Failed to create pastes table");

        // Migration: Add columns if they don't exist
        let _ = connection.execute("ALTER TABLE pastes ADD COLUMN edit_key_hash TEXT;");
        let _ = connection.execute("ALTER TABLE pastes ADD COLUMN burn_after_read INTEGER NOT NULL DEFAULT 0;");
        let _ = connection.execute("ALTER TABLE pastes ADD COLUMN expires_at INTEGER;");

        connection.execute("
            CREATE INDEX IF NOT EXISTS idx_pastes_created_at ON pastes(created_at DESC);
        ").expect("Failed to create index");

        // Migration: Add type column for workspace support
        let _ = connection.execute("ALTER TABLE pastes ADD COLUMN type TEXT NOT NULL DEFAULT 'paste';");
        connection.execute("CREATE INDEX IF NOT EXISTS idx_type ON pastes(type);").expect("Failed to create type index");

        Self {
            connection: Arc::new(Mutex::new(connection)),
        }
    }

    /// Lock the connection. A panic while holding the lock must not brick
    /// every later request, so poisoning is ignored: SQLite statements are
    /// atomic and leave no half-written Rust state behind.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.connection.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Generate a random alphanumeric ID (ThreadRng is a CSPRNG)
    fn generate_id(length: usize) -> String {
        rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(length)
            .map(char::from)
            .collect()
    }

    // Hash an edit key for storage. Edit keys carry ~190 bits of entropy,
    // so an unsalted fast hash is sufficient.
    fn hash_edit_key(edit_key: &str) -> String {
        BASE64.encode(Sha256::digest(edit_key.as_bytes()))
    }

    // Verify an edit key matches the stored hash
    fn verify_edit_key(edit_key: &str, stored_hash: &str) -> bool {
        constant_time_eq(Self::hash_edit_key(edit_key).as_bytes(), stored_hash.as_bytes())
    }

    fn validate_content(data: &str) -> Result<(), DbError> {
        if data.len() > MAX_PASTE_CHARACTERS {
            return Err(DbError::CharacterLimitExceeded(data.len(), MAX_PASTE_CHARACTERS));
        }
        if data.is_empty() {
            return Err(DbError::ClientEncryptionRequired);
        }
        Ok(())
    }

    fn validate_language(language: &str) -> Result<(), DbError> {
        if language.len() > MAX_LANGUAGE_LEN
            || !language.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(DbError::InvalidLanguage);
        }
        Ok(())
    }

    fn expiry_timestamp(expires_in_minutes: Option<u32>) -> Result<Option<i64>, DbError> {
        match expires_in_minutes {
            None => Ok(None),
            Some(m) if m == 0 || m > MAX_EXPIRES_IN_MINUTES => Err(DbError::InvalidExpiration),
            Some(m) => Ok(Some(Utc::now().timestamp() + i64::from(m) * 60)),
        }
    }

    fn id_exists(conn: &Connection, id: &str) -> Result<bool, DbError> {
        let mut stmt = conn.prepare("SELECT 1 FROM pastes WHERE id = ? LIMIT 1")?;
        stmt.bind((1, id))?;
        Ok(stmt.next()? == State::Row)
    }

    // Generate a unique paste ID with collision detection. Runs under the
    // same lock as the insert so two creators cannot claim the same ID.
    fn generate_unique_id(conn: &Connection) -> Result<String, DbError> {
        for retry in 0..MAX_ID_GENERATION_RETRIES {
            // Increase ID length with retries to reduce collision probability
            let length = BASE_ID_LENGTH + (retry as usize);
            let id = Self::generate_id(length);

            if !Self::id_exists(conn, &id)? {
                return Ok(id);
            }

            tracing::warn!("ID collision detected, retry {} with length {}", retry + 1, length + 1);
        }

        Err(DbError::IdGenerationFailed)
    }

    fn delete_row(conn: &Connection, id: &str) -> Result<bool, DbError> {
        let mut stmt = conn.prepare("DELETE FROM pastes WHERE id = ?")?;
        stmt.bind((1, id))?;
        stmt.next()?;
        Ok(conn.change_count() > 0)
    }

    /// Store client-encrypted data and return the record with its one-time edit key.
    fn insert_record(
        &self,
        data: String,
        language: String,
        record_type: &str,
        burn_after_read: bool,
        expires_at: Option<i64>,
    ) -> Result<Paste, DbError> {
        let edit_key = Self::generate_id(32);
        let edit_key_hash = Self::hash_edit_key(&edit_key);
        let created_at = Utc::now();

        let conn = self.conn();
        let id = Self::generate_unique_id(&conn)?;

        let mut stmt = conn.prepare(
            "INSERT INTO pastes (id, data, language, created_at, encryption_version, edit_key_hash, burn_after_read, expires_at, type) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )?;
        stmt.bind((1, id.as_str()))?;
        stmt.bind((2, data.as_str()))?;
        stmt.bind((3, language.as_str()))?;
        stmt.bind((4, created_at.timestamp()))?;
        stmt.bind((5, i64::from(ENCRYPTION_VERSION_CLIENT)))?;
        stmt.bind((6, edit_key_hash.as_str()))?;
        stmt.bind((7, i64::from(burn_after_read)))?;
        match expires_at {
            Some(exp) => stmt.bind((8, exp))?,
            None => stmt.bind((8, sqlite::Value::Null))?,
        }
        stmt.bind((9, record_type))?;
        stmt.next()?;

        Ok(Paste {
            id,
            data: String::new(), // Don't return the encrypted data on creation
            language,
            created_at,
            encryption_version: ENCRYPTION_VERSION_CLIENT,
            burn_after_read,
            expires_at: expires_at.map(timestamp_to_datetime),
            edit_key: Some(edit_key),
        })
    }

    /// Fetch a record for viewing.
    ///
    /// Expired records are deleted and reported missing. Burn-after-read
    /// records are deleted inside the same critical section as the read, so
    /// concurrent requests can never both receive the content; if the delete
    /// fails the content is not returned either.
    fn read_record(&self, id: &str, record_type: &str) -> Result<Option<StoredRecord>, DbError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT data, language, created_at, encryption_version, burn_after_read, expires_at FROM pastes WHERE id = ? AND type = ?"
        )?;
        stmt.bind((1, id))?;
        stmt.bind((2, record_type))?;
        if stmt.next()? != State::Row {
            return Ok(None);
        }

        let data = stmt.read::<String, _>(0)?;
        let language = stmt.read::<String, _>(1)?;
        let created_at = stmt.read::<i64, _>(2)?;
        let encryption_version = stmt.read::<i64, _>(3)?;
        let burn_after_read = stmt.read::<i64, _>(4)? != 0;
        let expires_at = stmt.read::<Option<i64>, _>(5)?;
        drop(stmt);

        if is_expired(expires_at) {
            Self::delete_row(&conn, id)?;
            return Ok(None);
        }

        if encryption_version != i64::from(ENCRYPTION_VERSION_CLIENT) {
            return Ok(None);
        }

        if burn_after_read {
            Self::delete_row(&conn, id)?;
        }

        Ok(Some(StoredRecord {
            data,
            language,
            created_at: timestamp_to_datetime(created_at),
            burn_after_read,
            expires_at: expires_at.map(timestamp_to_datetime),
        }))
    }

    /// Verify the edit key of a live (unexpired) record.
    fn authorize_edit(
        conn: &Connection,
        id: &str,
        record_type: &str,
        edit_key: &str,
    ) -> Result<EditableRecord, DbError> {
        let mut stmt = conn.prepare(
            "SELECT edit_key_hash, created_at, burn_after_read, expires_at FROM pastes WHERE id = ? AND type = ?"
        )?;
        stmt.bind((1, id))?;
        stmt.bind((2, record_type))?;
        if stmt.next()? != State::Row {
            return Err(DbError::PasteNotFound);
        }

        let stored_hash = stmt.read::<Option<String>, _>(0)?;
        let created_at = stmt.read::<i64, _>(1)?;
        let burn_after_read = stmt.read::<i64, _>(2)? != 0;
        let expires_at = stmt.read::<Option<i64>, _>(3)?;
        drop(stmt);

        if is_expired(expires_at) {
            Self::delete_row(conn, id)?;
            return Err(DbError::PasteNotFound);
        }

        match stored_hash {
            Some(hash) if !hash.is_empty() && Self::verify_edit_key(edit_key, &hash) => {
                Ok(EditableRecord {
                    created_at: timestamp_to_datetime(created_at),
                    burn_after_read,
                    expires_at: expires_at.map(timestamp_to_datetime),
                })
            }
            _ => Err(DbError::InvalidEditKey),
        }
    }

    pub fn create_paste(&self, paste_data: CreatePasteData) -> Result<Paste, DbError> {
        Self::validate_content(&paste_data.data)?;
        Self::validate_language(&paste_data.language)?;
        let expires_at = Self::expiry_timestamp(paste_data.expires_in_minutes)?;

        self.insert_record(
            paste_data.data,
            paste_data.language,
            RECORD_PASTE,
            paste_data.burn_after_read,
            expires_at,
        )
    }

    pub fn get_paste(&self, id: &str) -> Result<Option<Paste>, DbError> {
        Ok(self.read_record(id, RECORD_PASTE)?.map(|r| r.into_paste(id)))
    }

    pub fn update_paste(&self, id: &str, update_data: UpdatePasteData) -> Result<Paste, DbError> {
        Self::validate_content(&update_data.data)?;
        Self::validate_language(&update_data.language)?;

        let conn = self.conn();
        let record = Self::authorize_edit(&conn, id, RECORD_PASTE, &update_data.edit_key)?;

        let mut stmt = conn.prepare("UPDATE pastes SET data = ?, language = ? WHERE id = ? AND type = ?")?;
        stmt.bind((1, update_data.data.as_str()))?;
        stmt.bind((2, update_data.language.as_str()))?;
        stmt.bind((3, id))?;
        stmt.bind((4, RECORD_PASTE))?;
        stmt.next()?;

        Ok(Paste {
            id: id.to_string(),
            data: String::new(),
            language: update_data.language,
            created_at: record.created_at,
            encryption_version: ENCRYPTION_VERSION_CLIENT,
            burn_after_read: record.burn_after_read,
            expires_at: record.expires_at,
            edit_key: None,
        })
    }

    pub fn delete_paste_with_key(&self, id: &str, delete_data: DeletePasteData) -> Result<(), DbError> {
        let conn = self.conn();
        Self::authorize_edit(&conn, id, RECORD_PASTE, &delete_data.edit_key)?;
        Self::delete_row(&conn, id)?;
        Ok(())
    }

    /// Delete every expired record; returns how many were removed.
    pub fn purge_expired(&self) -> Result<usize, DbError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("DELETE FROM pastes WHERE expires_at IS NOT NULL AND expires_at < ?")?;
        stmt.bind((1, Utc::now().timestamp()))?;
        stmt.next()?;
        drop(stmt);
        Ok(conn.change_count())
    }

    fn query_i64(conn: &Connection, sql: &str) -> Result<i64, DbError> {
        let mut stmt = conn.prepare(sql)?;
        match stmt.next()? {
            State::Row => Ok(stmt.read::<Option<i64>, _>(0)?.unwrap_or(0)),
            State::Done => Ok(0),
        }
    }

    /// Retrieve dashboard statistics, optionally filtered by time range.
    ///
    /// Supports preset ranges (24h, 7d, 30d, 1y, all) and custom ranges
    /// with explicit start/end timestamps. All summary cards filter to
    /// the selected range.
    pub fn get_dashboard_stats(
        &self,
        range: &str,
        custom_start: Option<i64>,
        custom_end: Option<i64>,
    ) -> Result<DashboardStats, DbError> {
        let conn = self.conn();

        // Build the time filter WHERE clause for summary cards. Only
        // fixed strings and i64 values are interpolated.
        let time_filter = match range {
            "24h" => "WHERE created_at >= CAST(strftime('%s', 'now', '-24 hours') AS INTEGER)".to_string(),
            "7d" => "WHERE created_at >= CAST(strftime('%s', 'now', '-7 days') AS INTEGER)".to_string(),
            "30d" => "WHERE created_at >= CAST(strftime('%s', 'now', '-30 days') AS INTEGER)".to_string(),
            "1y" => "WHERE created_at >= CAST(strftime('%s', 'now', '-1 year') AS INTEGER)".to_string(),
            "custom" => {
                let s = custom_start.unwrap_or(0);
                let e = custom_end.unwrap_or(i64::MAX);
                format!("WHERE created_at >= {} AND created_at <= {}", s, e)
            }
            "all" => String::new(),
            _ => "WHERE created_at >= CAST(strftime('%s', 'now', '-7 days') AS INTEGER)".to_string(),
        };
        let and_or_where = if time_filter.is_empty() { "WHERE" } else { "AND" };

        let total_pastes = Self::query_i64(&conn, &format!("SELECT COUNT(*) FROM pastes {}", time_filter))?;
        let pending_expiration = Self::query_i64(
            &conn,
            &format!("SELECT COUNT(*) FROM pastes {} {} expires_at IS NOT NULL", time_filter, and_or_where),
        )?;
        let unread_pastes = Self::query_i64(
            &conn,
            &format!("SELECT COUNT(*) FROM pastes {} {} burn_after_read = 1", time_filter, and_or_where),
        )?;
        let total_size = Self::query_i64(
            &conn,
            &format!("SELECT COALESCE(SUM(LENGTH(data)), 0) FROM pastes {}", time_filter),
        )?;

        let mut language_stats = std::collections::HashMap::new();
        let lang_stmt = conn.prepare(format!(
            "SELECT language, COUNT(*) FROM pastes {} GROUP BY language",
            time_filter
        ))?;
        for row in lang_stmt.into_iter() {
            let row = row?;
            let language = row.try_read::<&str, _>(0)?.to_string();
            let count = row.try_read::<i64, _>(1)?;
            language_stats.insert(language, count);
        }

        // Time-series query
        let mut pastes_over_time = Vec::new();

        let hourly = "strftime('%Y-%m-%d %H:00', datetime(created_at, 'unixepoch'))";
        let daily = "date(datetime(created_at, 'unixepoch'))";
        let monthly = "strftime('%Y-%m', datetime(created_at, 'unixepoch'))";
        let bucket = match range {
            "24h" => hourly,
            "7d" | "30d" => daily,
            "custom" => {
                let span = custom_end.unwrap_or(0).saturating_sub(custom_start.unwrap_or(0));
                if span <= 172800 {
                    // <= 48 hours: hourly
                    hourly
                } else if span <= 7776000 {
                    // <= 90 days: daily
                    daily
                } else {
                    // > 90 days: monthly
                    monthly
                }
            }
            _ => monthly,
        };
        let time_query = format!(
            "SELECT {} as date, COUNT(*) as count FROM pastes {} GROUP BY date ORDER BY date ASC",
            bucket, time_filter
        );

        let time_stmt = conn.prepare(&time_query)?;
        for row in time_stmt.into_iter() {
            let row = row?;
            let date = row.try_read::<&str, _>(0)?.to_string();
            let count = row.try_read::<i64, _>(1)?;
            pastes_over_time.push(DailyPasteStats { date, count });
        }

        Ok(DashboardStats {
            total_pastes,
            pending_expiration,
            unread_pastes,
            total_size,
            language_stats,
            pastes_over_time,
        })
    }

    pub fn delete_paste_admin(&self, id: &str) -> Result<(), DbError> {
        if Self::delete_row(&self.conn(), id)? {
            Ok(())
        } else {
            Err(DbError::PasteNotFound)
        }
    }

    /// List pastes with dynamic filters, sorting, and pagination.
    /// Ciphertext never leaves the database; only its size is reported.
    ///
    /// Returns (pastes, total_count) for pagination metadata.
    pub fn list_pastes_filtered(
        &self,
        params: &PasteFilterParams,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<PasteListItem>, i64), DbError> {
        let conn = self.conn();

        // Build dynamic WHERE clause; every user value is bound, never interpolated.
        let mut conditions: Vec<&str> = Vec::new();
        let mut bind_values: Vec<sqlite::Value> = Vec::new();

        if let Some(lang) = &params.language {
            conditions.push("language = ?");
            bind_values.push(sqlite::Value::String(lang.clone()));
        }
        if let Some(pt) = &params.paste_type {
            conditions.push("type = ?");
            bind_values.push(sqlite::Value::String(pt.clone()));
        }
        if let Some(burn) = params.burn {
            conditions.push("burn_after_read = ?");
            bind_values.push(sqlite::Value::Integer(i64::from(burn)));
        }
        if let Some(has_exp) = params.expiration {
            conditions.push(if has_exp { "expires_at IS NOT NULL" } else { "expires_at IS NULL" });
        }
        if let Some(start) = params.start_date {
            conditions.push("created_at >= ?");
            bind_values.push(sqlite::Value::Integer(start));
        }
        if let Some(end) = params.end_date {
            conditions.push("created_at <= ?");
            bind_values.push(sqlite::Value::Integer(end));
        }
        if let Some(search) = &params.search {
            conditions.push("id LIKE ?");
            if search.contains('%') || search.contains('_') {
                bind_values.push(sqlite::Value::String(search.clone()));
            } else {
                bind_values.push(sqlite::Value::String(format!("%{}%", search)));
            }
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        // Whitelist sort columns
        let sort_col = match params.sort.as_str() {
            col @ ("id" | "language" | "created_at" | "type" | "burn_after_read" | "expires_at") => col,
            "size" => "LENGTH(data)",
            _ => "created_at",
        };
        let sort_dir = if params.order.eq_ignore_ascii_case("ASC") { "ASC" } else { "DESC" };

        // Count query
        let mut count_stmt = conn.prepare(format!("SELECT COUNT(*) FROM pastes {}", where_clause))?;
        for (i, val) in bind_values.iter().enumerate() {
            count_stmt.bind((i + 1, val))?;
        }
        let total = match count_stmt.next()? {
            State::Row => count_stmt.read::<i64, _>(0)?,
            State::Done => 0,
        };

        // Data query
        let data_sql = format!(
            "SELECT id, LENGTH(data) AS size, language, created_at, encryption_version, \
             burn_after_read, expires_at, type \
             FROM pastes {} ORDER BY {} {} LIMIT ? OFFSET ?",
            where_clause, sort_col, sort_dir
        );
        let mut data_stmt = conn.prepare(&data_sql)?;

        let bind_count = bind_values.len();
        for (i, val) in bind_values.iter().enumerate() {
            data_stmt.bind((i + 1, val))?;
        }
        data_stmt.bind((bind_count + 1, limit))?;
        data_stmt.bind((bind_count + 2, offset))?;

        let mut pastes = Vec::new();
        for row in data_stmt.into_iter() {
            let row = row?;
            let expires_at = row
                .try_read::<Option<i64>, _>("expires_at")?
                .map(|ts| timestamp_to_datetime(ts).to_rfc3339());
            pastes.push(PasteListItem {
                id: row.try_read::<&str, _>("id")?.to_string(),
                language: row.try_read::<&str, _>("language")?.to_string(),
                created_at: timestamp_to_datetime(row.try_read::<i64, _>("created_at")?).to_rfc3339(),
                size: row.try_read::<i64, _>("size")?,
                paste_type: row.try_read::<&str, _>("type")?.to_string(),
                burn_after_read: row.try_read::<i64, _>("burn_after_read")? != 0,
                has_expiration: expires_at.is_some(),
                expires_at,
                encryption_version: u8::try_from(row.try_read::<i64, _>("encryption_version")?).unwrap_or(0),
            });
        }

        Ok((pastes, total))
    }

    /// Bulk delete pastes by IDs.
    ///
    /// Returns (deleted_count, not_found_ids).
    pub fn bulk_delete_pastes(
        &self,
        ids: &[String],
    ) -> Result<(usize, Vec<String>), DbError> {
        let conn = self.conn();
        let mut deleted = 0usize;
        let mut not_found = Vec::new();

        for id in ids {
            if Self::delete_row(&conn, id)? {
                deleted += 1;
            } else {
                not_found.push(id.clone());
            }
        }

        Ok((deleted, not_found))
    }

    // ---- Workspace functions ----

    pub fn create_workspace(
        &self,
        data: String,
        burn_after_read: bool,
        expires_in_minutes: Option<u32>,
    ) -> Result<Paste, DbError> {
        Self::validate_content(&data)?;
        let expires_at = Self::expiry_timestamp(expires_in_minutes)?;

        self.insert_record(
            data,
            RECORD_WORKSPACE.to_string(),
            RECORD_WORKSPACE,
            burn_after_read,
            expires_at,
        )
    }

    pub fn get_workspace(&self, id: &str) -> Result<Option<Paste>, DbError> {
        Ok(self.read_record(id, RECORD_WORKSPACE)?.map(|r| r.into_paste(id)))
    }

    pub fn update_workspace(&self, id: &str, data: String, edit_key: String) -> Result<Paste, DbError> {
        Self::validate_content(&data)?;

        let conn = self.conn();
        let record = Self::authorize_edit(&conn, id, RECORD_WORKSPACE, &edit_key)?;

        let mut stmt = conn.prepare("UPDATE pastes SET data = ? WHERE id = ? AND type = ?")?;
        stmt.bind((1, data.as_str()))?;
        stmt.bind((2, id))?;
        stmt.bind((3, RECORD_WORKSPACE))?;
        stmt.next()?;

        Ok(Paste {
            id: id.to_string(),
            data: String::new(),
            language: RECORD_WORKSPACE.to_string(),
            created_at: record.created_at,
            encryption_version: ENCRYPTION_VERSION_CLIENT,
            burn_after_read: record.burn_after_read,
            expires_at: record.expires_at,
            edit_key: None,
        })
    }

    pub fn delete_workspace_with_key(&self, id: &str, edit_key: &str) -> Result<(), DbError> {
        let conn = self.conn();
        Self::authorize_edit(&conn, id, RECORD_WORKSPACE, edit_key)?;
        Self::delete_row(&conn, id)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Database {
        Database::open(":memory:")
    }

    fn paste(burn_after_read: bool) -> CreatePasteData {
        CreatePasteData {
            data: "ciphertext".to_string(),
            language: "rust".to_string(),
            burn_after_read,
            expires_in_minutes: None,
        }
    }

    fn set_expiry(db: &Database, id: &str, ts: i64) {
        let conn = db.conn();
        let mut stmt = conn.prepare("UPDATE pastes SET expires_at = ? WHERE id = ?").unwrap();
        stmt.bind((1, ts)).unwrap();
        stmt.bind((2, id)).unwrap();
        stmt.next().unwrap();
    }

    #[test]
    fn burn_after_read_is_served_exactly_once() {
        let db = Arc::new(db());
        let id = db.create_paste(paste(true)).unwrap().id;

        let readers: Vec<_> = (0..8)
            .map(|_| {
                let db = db.clone();
                let id = id.clone();
                std::thread::spawn(move || db.get_paste(&id).unwrap().is_some())
            })
            .collect();
        let served = readers.into_iter().map(|h| h.join().unwrap()).filter(|&s| s).count();

        assert_eq!(served, 1);
        assert!(db.get_paste(&id).unwrap().is_none());
    }

    #[test]
    fn paste_and_workspace_endpoints_do_not_cross() {
        let db = db();
        let p = db.create_paste(paste(false)).unwrap();
        let w = db.create_workspace("ciphertext".to_string(), false, None).unwrap();
        let p_key = p.edit_key.unwrap();
        let w_key = w.edit_key.unwrap();

        assert!(db.get_workspace(&p.id).unwrap().is_none());
        assert!(db.get_paste(&w.id).unwrap().is_none());

        let update = UpdatePasteData {
            data: "x".to_string(),
            language: "rust".to_string(),
            edit_key: w_key.clone(),
        };
        assert!(matches!(db.update_paste(&w.id, update), Err(DbError::PasteNotFound)));
        assert!(matches!(
            db.delete_workspace_with_key(&p.id, &p_key),
            Err(DbError::PasteNotFound)
        ));
        assert!(db.get_workspace(&w.id).unwrap().is_some());
    }

    #[test]
    fn expired_records_cannot_be_read_or_edited() {
        let db = db();
        let created = db.create_paste(paste(false)).unwrap();
        let key = created.edit_key.unwrap();
        set_expiry(&db, &created.id, Utc::now().timestamp() - 1);

        let update = UpdatePasteData {
            data: "x".to_string(),
            language: "rust".to_string(),
            edit_key: key,
        };
        assert!(matches!(db.update_paste(&created.id, update), Err(DbError::PasteNotFound)));
        assert!(db.get_paste(&created.id).unwrap().is_none());
    }

    #[test]
    fn purge_removes_only_expired_records() {
        let db = db();
        let expired = db.create_paste(paste(false)).unwrap().id;
        let live = db.create_paste(paste(false)).unwrap().id;
        set_expiry(&db, &expired, Utc::now().timestamp() - 1);
        set_expiry(&db, &live, Utc::now().timestamp() + 3600);

        assert_eq!(db.purge_expired().unwrap(), 1);
        assert!(db.get_paste(&live).unwrap().is_some());
    }

    #[test]
    fn wrong_or_missing_edit_key_is_rejected() {
        let db = db();
        let created = db.create_paste(paste(false)).unwrap();
        let delete = |key: &str| {
            db.delete_paste_with_key(&created.id, DeletePasteData { edit_key: key.to_string() })
        };
        assert!(matches!(delete("wrong"), Err(DbError::InvalidEditKey)));
        assert!(matches!(delete(""), Err(DbError::InvalidEditKey)));
        assert!(delete(created.edit_key.as_deref().unwrap()).is_ok());
        assert!(db.get_paste(&created.id).unwrap().is_none());
    }

    #[test]
    fn rejects_bad_language_and_expiration() {
        let db = db();
        let mut long_lang = paste(false);
        long_lang.language = "x".repeat(MAX_LANGUAGE_LEN + 1);
        assert!(matches!(db.create_paste(long_lang), Err(DbError::InvalidLanguage)));

        let mut control = paste(false);
        control.language = "rust\nINJECTED".to_string();
        assert!(matches!(db.create_paste(control), Err(DbError::InvalidLanguage)));

        for minutes in [0, MAX_EXPIRES_IN_MINUTES + 1] {
            let mut p = paste(false);
            p.expires_in_minutes = Some(minutes);
            assert!(matches!(db.create_paste(p), Err(DbError::InvalidExpiration)));
        }
    }

    #[test]
    fn edit_key_hash_format_is_stable() {
        // Existing rows store base64(SHA-256(edit_key)); changing the encoding
        // would lock owners out of their pastes.
        assert_eq!(
            Database::hash_edit_key("abc"),
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0="
        );
    }
}
