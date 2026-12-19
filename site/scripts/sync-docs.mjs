// The editable guides live in docs/user. Starlight reads the generated Markdown here.
import { mkdirSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const site = join(dirname(fileURLToPath(import.meta.url)), '..');
const guides = join(site, '..', 'docs', 'user');
const pageName = (file) => (file === 'README.md' ? 'index' : file.slice(0, -3));

for (const [locale, source] of [['ru', guides], ['en', join(guides, 'en')]]) {
  const out = join(site, 'src', 'content', 'docs', locale, 'guide');
  mkdirSync(out, { recursive: true });
  const files = readdirSync(source, { withFileTypes: true })
    .filter((file) => file.isFile() && file.name.endsWith('.md'))
    .map((file) => file.name)
    .sort();
  const generated = new Set();
  let order = 1;
  for (const file of files) {
    const name = pageName(file);
    const original = readFileSync(join(source, file), 'utf8').replace(/\r\n/g, '\n');
    const heading = original.match(/^# (.+)\n/);
    const title = heading ? heading[1] : name;
    const body = heading ? original.slice(heading[0].length) : original;
    const prefix = name === 'index' ? '' : '../';
    const content = body.replace(/\]\(([\w-]+)\.md(#[^)]*)?\)/g, (_, target, fragment = '') => {
      const route = target === 'README' ? (prefix || './') : prefix + target + '/';
      return '](' + route + fragment + ')';
    });
    const rank = name === 'index' ? 0 : order++;
    const outputName = name + '.md';
    generated.add(outputName);
    const metadata = ['---', 'title: ' + JSON.stringify(title), 'sidebar:', '  order: ' + rank, '---'];
    writeFileSync(join(out, outputName), metadata.join('\n') + '\n\n' + content);
  }
  for (const file of readdirSync(out, { withFileTypes: true })) {
    if (file.isFile() && file.name.endsWith('.md') && !generated.has(file.name)) {
      unlinkSync(join(out, file.name));
    }
  }
  console.log('sync-docs: ' + locale + ' ' + generated.size + ' pages');
}
