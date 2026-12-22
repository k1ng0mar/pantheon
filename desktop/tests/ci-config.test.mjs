import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile, readdir } from 'node:fs/promises';

// The CI config subtracts specs it cannot trust; this keeps that subtraction honest. A spec can
// leave CI only by being named with a reason, and every name has to be a real file that the local
// suite also runs — otherwise an exclusion silently covers a spec nobody can see any more.

const read = path => readFile(new URL(path, import.meta.url), 'utf8');
const config = await read('../playwright.ci.config.ts');
const local = await read('../playwright.config.ts');
const onDisk = new Set((await readdir(new URL('../tests/', import.meta.url))).filter(name => name.endsWith('.spec.ts')));

const arrayOf = (source, name) => {
  const start = source.indexOf(`${name}: [`);
  assert.ok(start > 0, `${name} is declared`);
  const end = source.indexOf('],', start);
  return source.slice(start, end);
};

const ignored = [...arrayOf(config, 'testIgnore').matchAll(/'(\*\*\/[a-z0-9-]+\.spec\.ts)'/g)].map(match => match[1]);
const localMatch = new Set([...arrayOf(local, 'testMatch').matchAll(/'(\*\*\/[a-z0-9-]+\.spec\.ts)'/g)].map(match => match[1]));

test('every spec the CI config skips is a real file the local suite also runs', () => {
  for (const pattern of ignored) {
    const file = pattern.replace('**/', '');
    assert.ok(onDisk.has(file), `${file} exists in tests/`);
    assert.ok(localMatch.has(pattern), `${file} is in playwright.config.ts's testMatch`);
  }
});

test('every skipped spec carries a reason on its own line', () => {
  const lines = arrayOf(config, 'testIgnore').split('\n');
  for (const line of lines) {
    const name = line.match(/'(\*\*\/[a-z0-9-]+\.spec\.ts)'/)?.[1];
    if (!name) continue;
    const reason = line.slice(line.indexOf(name) + name.length).trim();
    assert.match(reason, /^',\s*\/\/ \S/, `${name} has a // reason beside it`);
  }
});

test('the local suite runs every spec file that exists', () => {
  const missing = [...onDisk].filter(name => !localMatch.has(`**/${name}`));
  assert.deepEqual(missing, [], `spec files no testMatch runs: ${missing.join(', ')}`);
});
