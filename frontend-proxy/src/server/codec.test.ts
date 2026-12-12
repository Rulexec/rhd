// @vitest-environment node
import { afterEach, describe, expect, it } from 'vitest';
import {
  CODEC_RAW,
  CODEC_ZSTD,
  compressBlob,
  decodeTemplate,
  decompressBlob,
  encodeRawTemplate,
  encodeSpanTemplate
} from './codec.js';
import { createFixtureDb, putFixtureBlob, type FixtureDb } from './fixture.js';

const fixtures: FixtureDb[] = [];

function newFixture(): FixtureDb {
  const fixture = createFixtureDb();
  fixtures.push(fixture);
  return fixture;
}

afterEach(() => {
  for (const fixture of fixtures) {
    fixture.cleanup();
  }
  fixtures.length = 0;
});

describe('codec', () => {
  it('compresses repetitive payloads with zstd and keeps tiny payloads raw', () => {
    const tiny = compressBlob(Buffer.from('hi'));
    expect(tiny.codec).toBe(CODEC_RAW);
    expect(decompressBlob(tiny.codec, tiny.data).toString('utf8')).toBe('hi');

    const repeated = Buffer.from('{"role":"assistant","content":"hello world"}'.repeat(40));
    const zstd = compressBlob(repeated);
    expect(zstd.codec).toBe(CODEC_ZSTD);
    expect(zstd.data.length).toBeLessThan(repeated.length);
    expect(decompressBlob(zstd.codec, zstd.data)).toEqual(repeated);
  });

  it('rejects unknown blob codecs', () => {
    expect(() => decompressBlob(99, Buffer.from('x'))).toThrow(/unknown blob codec: 99/);
  });

  it('round-trips raw fallback templates including arbitrary bytes', () => {
    const fixture = newFixture();
    const raw = Buffer.from([0x00, 0xff, 0xfe, 0x41, 0x42, 0x80]);
    const { codec, template } = encodeRawTemplate(raw);
    expect(decodeTemplate(fixture.db, codec, template)).toEqual(raw);
  });

  it('reconstructs byte-exact span templates referencing deduplicated blobs', () => {
    const fixture = newFixture();
    const m0 = Buffer.from('{"role":"system","content":"be brief"}');
    const m1 = Buffer.from('{"role":"user","content":"Привет 🚀"}');
    const id0 = putFixtureBlob(fixture.db, m0);
    const id1 = putFixtureBlob(fixture.db, m1);

    const { codec, template } = encodeSpanTemplate(
      [Buffer.from('{"model":"glm-5.4","messages":['), Buffer.from(',')],
      [id0, id1],
      Buffer.from('],"stream":true}')
    );
    const rebuilt = decodeTemplate(fixture.db, codec, template).toString('utf8');
    expect(rebuilt).toBe(
      '{"model":"glm-5.4","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"Привет 🚀"}],"stream":true}'
    );
  });

  it('throws on truncated or unknown template tags', () => {
    const fixture = newFixture();
    expect(() => decodeTemplate(fixture.db, CODEC_RAW, Buffer.alloc(0))).toThrow(
      /empty request template/
    );
    expect(() => decodeTemplate(fixture.db, CODEC_RAW, Buffer.from([0x7f]))).toThrow(
      /unknown template framing tag/
    );
    expect(() => decodeTemplate(fixture.db, CODEC_RAW, Buffer.from([0x01, 0x01]))).toThrow(
      /truncated span template/
    );
  });
});
