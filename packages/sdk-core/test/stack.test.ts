import { describe, expect, it } from 'vitest';
import { parseStack } from '../src/index';

describe('stack parser golden strings', () => {
  it('Chrome / V8', () => {
    const stack = `TypeError: Cannot read properties of undefined (reading 'id')
    at submitOffer (https://app.example/_next/static/chunks/app-123.js:1:53211)
    at async Promise.all (index 0)
    at new OfferForm (https://app.example/_next/static/chunks/app-123.js:1:900)
    at Object.<anonymous> (webpack-internal:///./src/a.ts:10:5)
    at HTMLButtonElement.onClick [as handler] (https://app.example/main.js:2:14)
    at eval (eval at run (https://app.example/main.js:5:10), <anonymous>:1:1)
    at https://app.example/main.js:7:3
    at Array.map (<anonymous>)
    at <anonymous>`;
    const s = parseStack(stack)!;
    expect(s.format).toBe('js');
    expect(s.raw).toBe(stack);
    expect(s.frames).toEqual([
      { function: 'submitOffer', file: 'https://app.example/_next/static/chunks/app-123.js', line: 1, column: 53211, in_app: true },
      { function: 'Promise.all', file: 'index 0', in_app: true },
      { function: 'new OfferForm', file: 'https://app.example/_next/static/chunks/app-123.js', line: 1, column: 900, in_app: true },
      { function: 'Object.<anonymous>', file: 'webpack-internal:///./src/a.ts', line: 10, column: 5, in_app: true },
      { function: 'HTMLButtonElement.onClick [as handler]', file: 'https://app.example/main.js', line: 2, column: 14, in_app: true },
      { function: 'eval', file: 'https://app.example/main.js', line: 5, column: 10, in_app: true },
      { file: 'https://app.example/main.js', line: 7, column: 3, in_app: true },
      { function: 'Array.map', in_app: false },
    ]);
  });

  it('Node', () => {
    const stack = `Error: boom
    at handler (/srv/app/dist/server.js:120:15)
    at Layer.handle (/srv/app/node_modules/express/lib/router/layer.js:95:5)
    at process.processTicksAndRejections (node:internal/process/task_queues:95:5)
    at async file:///srv/app/dist/worker.mjs:3:1`;
    const s = parseStack(stack, { premapped: true })!;
    expect(s.premapped).toBe(true);
    expect(s.frames).toEqual([
      { function: 'handler', file: '/srv/app/dist/server.js', line: 120, column: 15, in_app: true },
      { function: 'Layer.handle', file: '/srv/app/node_modules/express/lib/router/layer.js', line: 95, column: 5, in_app: false },
      { function: 'process.processTicksAndRejections', file: 'node:internal/process/task_queues', line: 95, column: 5, in_app: false },
      { file: 'file:///srv/app/dist/worker.mjs', line: 3, column: 1, in_app: true },
    ]);
  });

  it('Firefox', () => {
    const stack = `submitOffer@https://app.example/static/app.js:10:15
onClick/<@https://app.example/static/app.js:20:7
@https://app.example/static/app.js:30:1
render@https://unpkg.com/react@18.3.1/umd/react.production.min.js:1:999
anonymous@https://app.example/static/app.js line 5 > eval:1:1`;
    const s = parseStack(stack)!;
    expect(s.format).toBe('js');
    expect(s.frames).toEqual([
      { function: 'submitOffer', file: 'https://app.example/static/app.js', line: 10, column: 15, in_app: true },
      { function: 'onClick/<', file: 'https://app.example/static/app.js', line: 20, column: 7, in_app: true },
      { file: 'https://app.example/static/app.js', line: 30, column: 1, in_app: true },
      { function: 'render', file: 'https://unpkg.com/react@18.3.1/umd/react.production.min.js', line: 1, column: 999, in_app: true },
      { file: 'https://app.example/static/app.js', line: 5, in_app: true },
    ]);
  });

  it('Safari / JavaScriptCore', () => {
    const stack = `submitOffer@https://app.example/static/app.js:10:15
forEach@[native code]
global code@https://app.example/static/app.js:40:2
https://app.example/static/app.js:50:9`;
    const s = parseStack(stack)!;
    expect(s.frames).toEqual([
      { function: 'submitOffer', file: 'https://app.example/static/app.js', line: 10, column: 15, in_app: true },
      { function: 'forEach', file: '[native code]', in_app: false },
      { file: 'https://app.example/static/app.js', line: 40, column: 2, in_app: true },
      { file: 'https://app.example/static/app.js', line: 50, column: 9, in_app: true },
    ]);
  });

  it('Hermes bytecode (release) keeps the bytecode offset as column', () => {
    const stack = `TypeError: undefined is not a function
    at submitOffer (address at index.android.bundle:1:53211)
    at anonymous (address at index.android.bundle:1:9042)
    at apply (native)
    ... skipping 12 frames
    at callFunctionReturnFlushedQueue (address at index.android.bundle:1:120)`;
    const s = parseStack(stack)!;
    expect(s.format).toBe('hermes');
    expect(s.frames).toEqual([
      { function: 'submitOffer', file: 'index.android.bundle', line: 1, column: 53211, in_app: true },
      { file: 'index.android.bundle', line: 1, column: 9042, in_app: true },
      { function: 'apply', file: '[native code]', in_app: false },
      { function: 'callFunctionReturnFlushedQueue', file: 'index.android.bundle', line: 1, column: 120, in_app: true },
    ]);
  });

  it('Hermes source form (dev) with forced format', () => {
    const stack = `Error: x
    at onPress (http://10.0.2.2:8081/index.bundle?platform=android&dev=true:1234:56)
    at anonymous (/Users/dev/app/src/App.tsx:10:3)`;
    const s = parseStack(stack, { format: 'hermes' })!;
    expect(s.format).toBe('hermes');
    expect(s.frames[0]).toEqual({ function: 'onPress', file: 'http://10.0.2.2:8081/index.bundle?platform=android&dev=true', line: 1234, column: 56, in_app: true });
    expect(s.frames[1]).toEqual({ file: '/Users/dev/app/src/App.tsx', line: 10, column: 3, in_app: true });
  });

  it('bounds and garbage', () => {
    expect(parseStack(undefined)).toBeUndefined();
    expect(parseStack('')).toBeUndefined();
    expect(parseStack('just a message with a@b.c')!.frames).toEqual([]);
    const deep = 'Error: x\n' + Array.from({ length: 500 }, (_, i) => `    at f${i} (/a.js:${i + 1}:1)`).join('\n');
    expect(parseStack(deep)!.frames).toHaveLength(128);
    expect(parseStack(deep, { includeRaw: false })!.raw).toBeUndefined();
  });
});
