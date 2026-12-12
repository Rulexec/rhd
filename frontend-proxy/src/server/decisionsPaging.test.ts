// @vitest-environment node
import { afterEach, describe, expect, it } from 'vitest';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import type Database from 'better-sqlite3';
import {
  ApiErrorSchema,
  DECISIONS_PAGE_SIZE,
  DecisionsResponseSchema
} from '../lib/api/schemas.js';
import { createFixtureDb, putFixtureBlob, type FixtureDb } from './fixture.js';
import { encodeRawTemplate } from './codec.js';
import { listDecisions } from './queries.js';
import { createApiMiddleware, parseDecisionsPage } from './routes.js';

/**
 * Paging of the decisions list route: the keyset cursor of `GET /api/decisions`
 * (`?limit=&before=`), its query validation and the 400s. (The list's row
 * mapping and the detail route are covered by decisions.test.ts.)
 */

const fixtures: FixtureDb[] = [];
const servers: http.Server[] = [];

afterEach(async () => {
  for (const server of servers) {
    server.closeAllConnections();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
  servers.length = 0;
  for (const fixture of fixtures) {
    fixture.cleanup();
  }
  fixtures.length = 0;
});

function newFixture(): FixtureDb {
  const fixture = createFixtureDb();
  fixtures.push(fixture);
  return fixture;
}

/** Logs `count` completed requests; their ids are 1..count. */
function seedCompleted(db: Database.Database, count: number): void {
  const stateBlobId = putFixtureBlob(db, JSON.stringify('charged twice'));
  const rawReq = encodeRawTemplate(Buffer.from('{"model":"any"}', 'utf-8'));
  const insertReq = db.prepare(
    `INSERT INTO decision_requests (ts, path, status, provider, attempts, state_blob_id)
     VALUES ('2026-11-27T10:00:00+00:00', '/decisions', 200, 'alpha', 1, ?)`
  );
  const insertRaw = db.prepare(
    `INSERT INTO decision_raw (decision_id, request_codec, request_template)
     VALUES (?, ?, ?)`
  );
  db.transaction(() => {
    for (let i = 0; i < count; i++) {
      const id = Number(insertReq.run(stateBlobId).lastInsertRowid);
      insertRaw.run(id, rawReq.codec, rawReq.template);
    }
  })();
}

/** Serves the API middleware over HTTP; returns its base URL. */
async function startApiServer(db: Database.Database): Promise<string> {
  const middleware = createApiMiddleware({ raw: db });
  const server = http.createServer((req, res) => {
    middleware(req, res, () => {
      res.statusCode = 404;
      res.end();
    });
  });
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}

const ids = (page: { decisions: { id: number }[] }) => page.decisions.map((row) => row.id);

describe('listDecisions paging', () => {
  it('walks the list newest first: nextBefore is the lowest id of the page', () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 5);

    const first = listDecisions(fixture.db, { limit: 2, before: null });
    expect(ids(first)).toEqual([5, 4]);
    expect(first.nextBefore).toBe(4);
    expect(first.total).toBe(5);

    const second = listDecisions(fixture.db, { limit: 2, before: first.nextBefore });
    expect(ids(second)).toEqual([3, 2]);
    expect(second.nextBefore).toBe(2);

    const third = listDecisions(fixture.db, { limit: 2, before: second.nextBefore });
    expect(ids(third)).toEqual([1]);
    expect(third.nextBefore).toBeNull();
    expect(third.total).toBe(5);
  });

  it('ends the list when exactly limit rows remain', () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 5);

    const page = listDecisions(fixture.db, { limit: 5, before: null });

    expect(page.decisions).toHaveLength(5);
    expect(page.nextBefore).toBeNull();
  });

  it('returns an ended empty page before the oldest id', () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 1);

    expect(listDecisions(fixture.db, { limit: 2, before: 1 })).toEqual({
      decisions: [],
      nextBefore: null,
      total: 1
    });
  });

  it('does not shift rows between pages when requests are logged in between', () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 5);
    const first = listDecisions(fixture.db, { limit: 2, before: null });

    // Two more requests come in while the user is on the first page.
    seedCompleted(fixture.db, 2);
    const second = listDecisions(fixture.db, { limit: 2, before: first.nextBefore });

    expect(ids(second)).toEqual([3, 2]);
    expect(second.total).toBe(7);
  });
});

describe('parseDecisionsPage', () => {
  it('defaults to the newest DECISIONS_PAGE_SIZE rows', () => {
    expect(parseDecisionsPage(new URLSearchParams())).toEqual({
      limit: DECISIONS_PAGE_SIZE,
      before: null
    });
  });

  it('reads limit and the keyset cursor', () => {
    expect(parseDecisionsPage(new URLSearchParams('?limit=50&before=1234'))).toEqual({
      limit: 50,
      before: 1234
    });
  });

  it('rejects a limit that is not an integer in 1..MAX_DECISIONS_PAGE_SIZE', () => {
    for (const limit of ['0', '-1', '1001', '1.5', 'abc', '']) {
      const result = parseDecisionsPage(new URLSearchParams(`?limit=${limit}`));
      expect(typeof result === 'string' && result.startsWith('limit must be')).toBe(true);
    }
  });

  it('rejects a cursor that is not a positive integer', () => {
    for (const before of ['0', '-3', '1.5', 'abc', '']) {
      const result = parseDecisionsPage(new URLSearchParams(`?before=${before}`));
      expect(typeof result === 'string' && result.startsWith('before must be')).toBe(true);
    }
  });
});

describe('decisions paging over HTTP', () => {
  it('serves the requested page with the cursor of the next one', async () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 4);
    const base = await startApiServer(fixture.db);

    const first = DecisionsResponseSchema.parse(
      await (await fetch(`${base}/api/decisions?limit=2`)).json()
    );
    expect(ids(first)).toEqual([4, 3]);
    expect(first.nextBefore).toBe(3);
    expect(first.total).toBe(4);

    const second = DecisionsResponseSchema.parse(
      await (await fetch(`${base}/api/decisions?limit=2&before=${first.nextBefore}`)).json()
    );
    expect(ids(second)).toEqual([2, 1]);
    expect(second.nextBefore).toBeNull();
  });

  it('rejects an invalid limit or cursor with a 400 JSON error', async () => {
    const fixture = newFixture();
    seedCompleted(fixture.db, 1);
    const base = await startApiServer(fixture.db);

    for (const query of ['limit=0', 'limit=abc', 'limit=1001', 'before=-1', 'before=abc']) {
      const response = await fetch(`${base}/api/decisions?${query}`);
      expect(response.status).toBe(400);
      expect(ApiErrorSchema.parse(await response.json()).error).toMatch(/limit|before/);
    }
  });
});
