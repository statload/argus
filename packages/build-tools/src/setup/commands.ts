/**
 * Shell commands as package.json scripts, Dockerfiles and CI steps write them, split into simple
 * commands and words. Quoting is honoured; anything with substitutions or here-docs is still
 * split, but its words are only used to recognise a program name and its file argument.
 */
export function shellWords(command: string): string[][] {
  const commands: string[][] = [];
  let words: string[] = [];
  let word = '';
  let inWord = false;
  const flushWord = (): void => {
    if (inWord) words.push(word);
    word = '';
    inWord = false;
  };
  const flushCommand = (): void => {
    flushWord();
    if (words.length > 0) commands.push(words);
    words = [];
  };
  for (let i = 0; i < command.length; i++) {
    const c = command[i]!;
    if (c === "'" || c === '"') {
      const end = command.indexOf(c, i + 1);
      word += command.slice(i + 1, end === -1 ? command.length : end);
      inWord = true;
      i = end === -1 ? command.length : end;
    } else if (c === '\\' && i + 1 < command.length) {
      word += command[++i];
      inWord = true;
    } else if (c === '&' || c === '|' || c === ';' || c === '\n' || c === '(' || c === ')') {
      flushCommand();
    } else if (c === ' ' || c === '\t') flushWord();
    else {
      word += c;
      inWord = true;
    }
  }
  flushCommand();
  return commands;
}

export interface ProcessCommand {
  runner: 'node' | 'tsx' | 'ts-node' | 'bun' | 'nodemon' | 'next' | 'expo';
  /** The script / file the runner starts (relative as written). */
  file: string | undefined;
  /** `next build`, `expo export` … */
  subcommand: string | undefined;
  /** Modules loaded before the entry: `-r` / `--require` / `--import` / `--loader`. */
  preload: string[];
  flags: string[];
  env: Record<string, string>;
}

const VALUE_FLAGS = new Set(['-r', '--require', '--import', '--loader', '--experimental-loader', '--env-file', '--conditions', '-C', '--tsconfig', '--max-old-space-size', '--inspect-port', '--title']);
const PRELOAD_FLAGS = new Set(['-r', '--require', '--import', '--loader', '--experimental-loader']);

/** Recognises `node x.js`, `tsx watch src/index.ts`, `next build --turbopack`, behind `cross-env A=b` / `dotenv --` / `npx` / `pnpm exec`. */
export function processCommands(command: string): ProcessCommand[] {
  const out: ProcessCommand[] = [];
  for (let words of shellWords(command)) {
    const env: Record<string, string> = {};
    for (;;) {
      const w = words[0];
      if (w === undefined) break;
      const assign = /^([A-Za-z_][A-Za-z0-9_]*)=(.*)$/.exec(w);
      if (assign) {
        env[assign[1]!] = assign[2]!;
        words = words.slice(1);
      } else if (w === 'cross-env' || w === 'env' || w === 'npx' || w === 'exec') words = words.slice(1);
      else if ((w === 'pnpm' || w === 'yarn' || w === 'npm' || w === 'bunx') && (words[1] === 'exec' || words[1] === 'dlx')) words = words.slice(2);
      else if (w === 'dotenv' || w === 'dotenv-cli') {
        const dash = words.indexOf('--');
        words = dash === -1 ? [] : words.slice(dash + 1);
      } else if (/(^|\/)node_modules\/\.bin\//.test(w)) words = [w.replace(/^(.*\/)?node_modules\/\.bin\//, ''), ...words.slice(1)];
      else break;
    }
    const prog = words[0];
    if (!prog) continue;
    const name = prog.replace(/^.*\//, '');
    const runner = name === 'node' || name === 'tsx' || name === 'ts-node' || name === 'bun' || name === 'nodemon' || name === 'next' || name === 'expo' ? name : undefined;
    if (!runner) continue;
    const cmd: ProcessCommand = { runner, file: undefined, subcommand: undefined, preload: [], flags: [], env };
    let rest = words.slice(1);
    if (runner === 'next' || runner === 'expo') {
      cmd.subcommand = rest[0];
      cmd.flags = rest.slice(1).filter((w) => w.startsWith('-'));
      out.push(cmd);
      continue;
    }
    if ((runner === 'tsx' || runner === 'bun') && (rest[0] === 'watch' || rest[0] === 'run')) rest = rest.slice(1);
    for (let i = 0; i < rest.length; i++) {
      const w = rest[i]!;
      if (w.startsWith('-')) {
        const [flag, inline] = w.split('=', 2) as [string, string | undefined];
        cmd.flags.push(flag);
        const value = inline ?? (VALUE_FLAGS.has(flag) ? rest[++i] : undefined);
        if (PRELOAD_FLAGS.has(flag) && value) cmd.preload.push(value);
        continue;
      }
      cmd.file = w;
      break;
    }
    if (cmd.file || cmd.preload.length > 0) out.push(cmd);
  }
  return out;
}

/** `CMD ["node", "x"]` / `CMD node x` / `ENTRYPOINT …` of a Dockerfile, last one of each kind per stage. */
export function dockerCommands(dockerfile: string): { instruction: string; command: string; line: number }[] {
  const out: { instruction: string; command: string; line: number }[] = [];
  const lines = dockerfile.split('\n');
  for (let i = 0; i < lines.length; i++) {
    let line = lines[i]!.trim();
    const start = i;
    while (line.endsWith('\\') && i + 1 < lines.length) line = `${line.slice(0, -1)} ${lines[++i]!.trim()}`;
    const m = /^(CMD|ENTRYPOINT)\s+(.*)$/i.exec(line);
    if (!m) continue;
    let command = m[2]!.trim();
    if (command.startsWith('[')) {
      try {
        const arr = JSON.parse(command) as unknown;
        if (Array.isArray(arr)) command = arr.map((a) => (/\s/.test(String(a)) ? `'${String(a)}'` : String(a))).join(' ');
      } catch {
        // Not JSON: Docker runs it with a shell, and so do we.
      }
    }
    out.push({ instruction: m[1]!.toUpperCase(), command, line: start + 1 });
  }
  return out;
}
