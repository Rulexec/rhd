/* tslint:disable */
/* eslint-disable */

/**
 * JS-facing mirror of [`partial::ActiveToken`].
 *
 * `start`/`end` are char (code point) indices into the input text; `end`
 * is one past the `[A-Za-z0-9_]` run and may extend past the caret.
 */
export class ActiveTokenJs {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Char index one past the token's word run (may extend past the caret).
     */
    readonly end: number;
    /**
     * The typed span between the `/` and the caret.
     */
    readonly query: string;
    /**
     * Char (code point) index of the token's `/`.
     */
    readonly start: number;
}

/**
 * JS binding for [`partial::active_token`] (JS name: `active_token`).
 *
 * `caret` is a char (code point) index into `text`; returns `undefined`
 * for dead positions. The typed token is never checked against `names` —
 * it is what the user is completing.
 */
export function active_token(text: string, caret: number, names: string[]): ActiveTokenJs | undefined;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_activetokenjs_free: (a: number, b: number) => void;
    readonly active_token: (a: number, b: number, c: number, d: number, e: number) => number;
    readonly activetokenjs_end: (a: number) => number;
    readonly activetokenjs_query: (a: number) => [number, number];
    readonly activetokenjs_start: (a: number) => number;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
