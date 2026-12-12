import fs from 'node:fs';
import path from 'node:path';
import Database from 'better-sqlite3';

/** File name of the logging database inside the configured directory (matches rhd_ai_proxy). */
export const DB_FILE_NAME = 'chats.sqlite3';

/**
 * Logging schema version this viewer understands (mirror of `SCHEMA_VERSION` in
 * packages/rhd_ai_proxy/src/logging/schema.rs — the viewer must not depend on the
 * Rust crate). Databases stamped with any other version are rejected at open.
 */
export const EXPECTED_LOGGING_SCHEMA_VERSION = 5;

/** How long queries wait on the database lock before failing (concurrent proxy writers). */
const BUSY_TIMEOUT_MS = 5000;

/**
 * The remedy for a database this viewer cannot open. Three cases, matching the
 * proxy: an unversioned file (from before versioning) must be deleted or moved,
 * a stamped pre-v5 database (v2–v4) is migrated offline with `rhd_ai_proxy
 * migrate`, and a newer file can only be read by a newer viewer.
 */
function schemaVersionRemedy(version: unknown, dbFile: string): string {
  if (typeof version === 'number' && version === 0) {
    return (
      `The database predates schema versioning and rhd_ai_proxy rejects it too: ` +
      `delete or move the file, then run the proxy once with logging enabled to start fresh.`
    );
  }
  if (typeof version === 'number' && version < EXPECTED_LOGGING_SCHEMA_VERSION) {
    return (
      `Stop rhd_ai_proxy and run \`rhd_ai_proxy migrate ${dbFile}\` to migrate it ` +
      `to schema version ${EXPECTED_LOGGING_SCHEMA_VERSION}.`
    );
  }
  return `The database was written by a newer rhd_ai_proxy: update this viewer. Do not delete the file.`;
}

/**
 * Handle to the opened logging database.
 *
 * Opened in normal (read-write) mode on purpose: SQLite cannot open a WAL-mode
 * database read-only when no writer is attached (the -shm file needs write
 * access for recovery), and the proxy may well be offline while the viewer is
 * used. Read-only behavior is enforced by the query layer (queries.ts contains
 * only SELECTs). WAL lets the proxy write concurrently while we read.
 */
export interface LogsDb {
  raw: Database.Database;
}

export function openLogsDb(logsDir: string): LogsDb {
  const dbFile = path.join(logsDir, DB_FILE_NAME);
  if (!fs.existsSync(dbFile)) {
    throw new Error(
      `logging database not found at ${dbFile}. ` +
        `Start rhd_ai_proxy with proxy.logging enabled (logging.path = ${logsDir}) ` +
        `so the database is created, then restart this dev server.`
    );
  }
  const raw = new Database(dbFile);
  raw.pragma(`busy_timeout = ${BUSY_TIMEOUT_MS}`);

  const version = raw.pragma('user_version', { simple: true });
  if (version !== EXPECTED_LOGGING_SCHEMA_VERSION) {
    raw.close();
    throw new Error(
      `logging database at ${dbFile} has schema version ${version}, but this viewer ` +
        `understands version ${EXPECTED_LOGGING_SCHEMA_VERSION}. ${schemaVersionRemedy(version, dbFile)}`
    );
  }
  return { raw };
}

export function closeLogsDb(db: LogsDb): void {
  db.raw.close();
}
