// @vitest-environment node
import { afterEach, describe, expect, it } from 'vitest';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import type Database from 'better-sqlite3';
import {
  ApiErrorSchema,
  DECISIONS_PAGE_SIZE,
  DecisionDetailSchema,
  DecisionsResponseSchema
} from '../lib/api/schemas.js';
import type { DecisionsPage } from '../lib/api/schemas.js';
import {
  createFixtureDb,
  putFixtureBlob,
  seedDecision,
  type FixtureDb,
  type SeedDecision
} from './fixture.js';
import { getDecisionDetail, listDecisions } from './queries.js';
import { createApiMiddleware, matchApiRoute } from './routes.js';

/**
 * Query and HTTP tests for the Decisions endpoints: `GET /api/decisions`
 * (row mapping of one page, no bodies) and `GET /api/decisions/:id` (summary +
 * raw bodies). The paging of the list is covered by decisionsPaging.test.ts.
 */

/** The page a client gets without query parameters. */
const FIRST_PAGE: DecisionsPage = { limit: DECISIONS_PAGE_SIZE, before: null };

/** Fixtures created during a test, torn down in afterEach. */
const fixtures: FixtureDb[] = [];
/** HTTP servers started during a test, closed in afterEach. */
const servers: http.Server[] = [];

function newFixture(): FixtureDb {
  const fixture = createFixtureDb();
  fixtures.push(fixture);
  return fixture;
}

/** Serves the API middleware over HTTP; returns its base URL. */
async function startApiServer(db: Database.Database): Promise<string> {
  const middleware = createApiMiddleware({ raw: db });
  // Connect handlers require a `next` callback; the API middleware never calls
  // it for /api paths (it responds or errors), so a terminal 404 suffices.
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

const STATE = 'I was charged twice for my subscription.';
const QUESTIONS = { refund: { type: 'noul', instructions: 'Is a refund being asked for?' } };
const ANSWERS = { refund: { type: 'noul', noul: 0.8 } };
/** The usage of an OpenRouter decisions reply: tokens and the credits charged. */
const USAGE = { input_tokens: 475, output_tokens: 74, cost: 0.00001995 };

/** A completed request as the proxy logs it. */
function completed(overrides: Partial<SeedDecision> = {}): SeedDecision {
  return {
    ts: '2026-11-27T10:00:00+00:00',
    path: '/decisions',
    model: 'any',
    status: 200,
    durationMs: 42,
    error: null,
    provider: 'alpha',
    attempts: 1,
    state: STATE,
    questions: QUESTIONS,
    answers: ANSWERS,
    // `any` requested; the reply names the answering provider's model and its usage.
    responseModel: 'typesafe/jev-1.14',
    usage: USAGE,
    requestBody: JSON.stringify({ model: 'any', state: STATE, questions: QUESTIONS }),
    responseBody: JSON.stringify({ id: 'dec-1-0', provider: 'alpha', answers: ANSWERS }),
    ...overrides
  };
}

describe('matchApiRoute (decisions)', () => {
  it('matches the decisions list and detail routes, and nothing similar', () => {
    expect(matchApiRoute('/api/decisions')).toEqual({ route: 'decisions' });
    expect(matchApiRoute('/api/decisions/7')).toEqual({
      route: 'decision-detail',
      decisionId: 7
    });
    expect(matchApiRoute('/api/decisions/abc')).toBeUndefined();
    expect(matchApiRoute('/api/decisions/7/raw')).toBeUndefined();
    expect(matchApiRoute('/api/decisions/')).toBeUndefined();
  });
});

describe('listDecisions', () => {
  it('returns an empty, ended page for an empty table', () => {
    const fixture = newFixture();
    expect(listDecisions(fixture.db, FIRST_PAGE)).toEqual({
      decisions: [],
      nextBefore: null,
      total: 0
    });
  });

  it('lists requests newest first and never the raw bodies', () => {
    const fixture = newFixture();
    const first = seedDecision(fixture.db, completed({ model: 'model-a' }));
    const second = seedDecision(fixture.db, completed({ model: 'model-b' }));
    const third = seedDecision(fixture.db, completed({ model: 'any' }));

    const decisions = listDecisions(fixture.db, FIRST_PAGE).decisions;
    expect(decisions.map((decision) => decision.id)).toEqual([third, second, first]);
    // No body keys in the list payload: the exact key set, and no body content.
    expect(Object.keys(decisions[0]!).sort()).toEqual([
      'answers',
      'attempts',
      'cost',
      'durationMs',
      'error',
      'id',
      'model',
      'path',
      'provider',
      'questions',
      'responseModel',
      'state',
      'status',
      'ts',
      'usage'
    ]);
    const payload = JSON.stringify(decisions);
    expect(payload).not.toContain('requestBody');
    expect(payload).not.toContain('responseBody');
    expect(payload).not.toContain('dec-1-0');
  });

  it('maps a completed row and parses the three JSON columns', () => {
    const fixture = newFixture();
    const id = seedDecision(fixture.db, completed());
    expect(listDecisions(fixture.db, FIRST_PAGE).decisions).toEqual([
      {
        id,
        ts: '2026-11-27T10:00:00+00:00',
        path: '/decisions',
        model: 'any',
        status: 200,
        durationMs: 42,
        error: null,
        provider: 'alpha',
        attempts: 1,
        state: STATE,
        questions: QUESTIONS,
        answers: ANSWERS,
        responseModel: 'typesafe/jev-1.14',
        usage: USAGE,
        cost: 0.00001995
      }
    ]);
  });

  it('reads no cost from a usage without a numeric one, and nothing from a corrupt column', () => {
    const fixture = newFixture();
    seedDecision(fixture.db, completed({ usage: { input_tokens: 3 } }));
    seedDecision(fixture.db, completed({ usage: { cost: 'cheap' } }));
    seedDecision(
      fixture.db,
      completed({ responseModel: null, usage: undefined, responseBody: null })
    );
    // A usage column that is not JSON, as a database written by hand could hold.
    fixture.db.prepare('UPDATE decision_requests SET usage = ? WHERE id = 3').run('not json');

    const decisions = listDecisions(fixture.db, FIRST_PAGE).decisions;
    // Newest first: the corrupt column, the string cost, the cost-less usage.
    expect(decisions.map((decision) => decision.cost)).toEqual([null, null, null]);
    expect(decisions.map((decision) => decision.usage)).toEqual([
      'not json',
      { cost: 'cheap' },
      { input_tokens: 3 }
    ]);
    expect(decisions.map((decision) => decision.responseModel)).toEqual([
      null,
      'typesafe/jev-1.14',
      'typesafe/jev-1.14'
    ]);
  });

  it('parses an array state with media parts and nested questions', () => {
    const fixture = newFixture();
    const state = ['Photo:', { type: 'image_url', image_url: { url: 'data:image/jpeg;base64,AAAA' } }];
    const questions = { has_logo: { type: 'noul', instructions: 'A logo?' }, box: { type: 'box' } };
    seedDecision(fixture.db, completed({ state, questions, answers: { has_logo: { type: 'refusal' } } }));

    expect(listDecisions(fixture.db, FIRST_PAGE).decisions[0]).toMatchObject({ state, questions, answers: { has_logo: { type: 'refusal' } } });
  });

  it('maps NULL columns to null: an in-flight request', () => {
    const fixture = newFixture();
    const id = seedDecision(fixture.db, { ts: '2026-11-27T10:00:05+00:00', requestBody: '{"model":"any"}' });
    expect(listDecisions(fixture.db, FIRST_PAGE).decisions).toEqual([
      {
        id,
        ts: '2026-11-27T10:00:05+00:00',
        path: '/decisions',
        model: null,
        status: null,
        durationMs: null,
        error: null,
        provider: null,
        attempts: null,
        state: null,
        questions: null,
        answers: null,
        responseModel: null,
        usage: null,
        cost: null
      }
    ]);
  });

  it('maps a failed chain: its status, the upstream error, no provider and no answers', () => {
    const fixture = newFixture();
    seedDecision(fixture.db, completed({ status: 503, provider: null, attempts: 2, answers: null, error: 'upstream unavailable' }));

    expect(listDecisions(fixture.db, FIRST_PAGE).decisions[0]).toMatchObject({
      status: 503,
      error: 'upstream unavailable',
      provider: null,
      attempts: 2,
      answers: null
    });
  });

  it('passes a corrupt JSON blob through as raw text instead of throwing', () => {
    const fixture = newFixture();
    seedDecision(fixture.db, completed());
    const corruptId = putFixtureBlob(fixture.db, 'not json');
    fixture.db
      .prepare('UPDATE decision_requests SET state_blob_id = ?, questions_blob_id = NULL')
      .run(corruptId);

    const decision = listDecisions(fixture.db, FIRST_PAGE).decisions[0]!;
    expect(decision.state).toBe('not json');
    expect(decision.questions).toBeNull();
  });
});

describe('getDecisionDetail', () => {
  it('returns the summary and both bodies as UTF-8 text', () => {
    const fixture = newFixture();
    const seed = completed();
    const id = seedDecision(fixture.db, seed);

    const detail = getDecisionDetail(fixture.db, id)!;
    expect(detail.summary).toEqual(listDecisions(fixture.db, FIRST_PAGE).decisions[0]);
    expect(detail.requestBody).toBe(seed.requestBody);
    expect(detail.responseBody).toBe(seed.responseBody);
  });

  it('returns a null response body while the request is in flight', () => {
    const fixture = newFixture();
    const id = seedDecision(fixture.db, { requestBody: 'not json' });

    const detail = getDecisionDetail(fixture.db, id)!;
    expect(detail.requestBody).toBe('not json');
    expect(detail.responseBody).toBeNull();
    expect(detail.summary.status).toBeNull();
  });

  it('returns null for an unknown id', () => {
    const fixture = newFixture();
    seedDecision(fixture.db, completed());
    expect(getDecisionDetail(fixture.db, 9999)).toBeNull();
  });
});

describe('decisions API over HTTP', () => {
  it('serves the list and the detail with valid contract bodies', async () => {
    const fixture = newFixture();
    const older = seedDecision(fixture.db, completed({ model: 'model-a' }));
    const newer = seedDecision(fixture.db, completed({ status: null, provider: null, durationMs: null, answers: null, responseBody: null }));
    const base = await startApiServer(fixture.db);

    const listResponse = await fetch(`${base}/api/decisions`);
    expect(listResponse.status).toBe(200);
    const listText = await listResponse.text();
    expect(listText).not.toContain('requestBody');
    const list = DecisionsResponseSchema.parse(JSON.parse(listText));
    expect(list.decisions.map((decision) => decision.id)).toEqual([newer, older]);
    expect(list.nextBefore).toBeNull();
    expect(list.total).toBe(2);

    const detailResponse = await fetch(`${base}/api/decisions/${older}`);
    expect(detailResponse.status).toBe(200);
    const detail = DecisionDetailSchema.parse(await detailResponse.json());
    expect(detail.summary.id).toBe(older);
    expect(detail.responseBody).toContain('dec-1-0');

    const inFlightResponse = await fetch(`${base}/api/decisions/${newer}`);
    expect(DecisionDetailSchema.parse(await inFlightResponse.json()).responseBody).toBeNull();
  });

  it('returns 404 JSON errors for an unknown decision id', async () => {
    const fixture = newFixture();
    seedDecision(fixture.db, completed());
    const base = await startApiServer(fixture.db);

    const response = await fetch(`${base}/api/decisions/999`);
    expect(response.status).toBe(404);
    expect(ApiErrorSchema.parse(await response.json()).error).toContain('999');
  });

  it('rejects non-GET methods on the decisions routes with 405', async () => {
    const fixture = newFixture();
    const base = await startApiServer(fixture.db);

    const response = await fetch(`${base}/api/decisions`, { method: 'POST' });
    expect(response.status).toBe(405);
    expect(ApiErrorSchema.parse(await response.json()).error).toContain('read-only');
  });
});
