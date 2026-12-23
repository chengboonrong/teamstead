// Writes the page as one file, and the licences of the packages inside it.
import {build} from 'esbuild';
import {readFileSync, readdirSync, writeFileSync} from 'node:fs';

process.chdir(import.meta.dirname);
const {outputFiles, metafile} = await build({
  entryPoints: ['main.js'],
  bundle: true,
  format: 'esm',
  target: 'es2022',
  minify: true,
  charset: 'utf8',
  legalComments: 'none',
  metafile: true,
  write: false,
});

const script = outputFiles[0].text.trim().replaceAll('</script', '<\\/script');
writeFileSync(
  '../src/mcp/card.html',
  `<!doctype html>
<!-- Built from rust/app/card. The packages inside and their licences: LICENSES/card.txt -->
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Teamstead</title>
<style>
${readFileSync('style.css', 'utf8').trim()}
</style>
<body data-screen="{screen}" hidden>
<main>
<p id="status" role="status" tabindex="-1">One moment…</p>
<div id="app"></div>
</main>
<script type="module">${script}</script>
</body>
</html>
`,
);

const folders = new Set();
for (const input of Object.keys(metafile.inputs)) {
  const folder = /^.*node_modules\/(?:@[^/]+\/)?[^/]+/.exec(input)?.[0];
  if (folder) folders.add(folder);
}
const texts = [...folders].sort().map(folder => {
  const {name, version, license} = JSON.parse(readFileSync(`${folder}/package.json`, 'utf8'));
  const file = readdirSync(folder).find(f => /^licen[cs]e/i.test(f));
  if (!file) throw new Error(`${name} has no licence file`);
  return `${'='.repeat(80)}\n${name} ${version} (${license})\n${'='.repeat(80)}\n\n${readFileSync(`${folder}/${file}`, 'utf8').trim()}\n`;
});
writeFileSync('../../../LICENSES/card.txt', texts.join('\n'));
