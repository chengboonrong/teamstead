// Checks the MCP endpoint with the official MCP conformance suite (ADR-168). Run it from the
// repository root with a migrated, disposable database and a debug build, as rust/replay.sh.
// The suite only names what fails. To see why, run that scenario alone: add --scenario <name>.
import {execFileSync, spawn} from 'node:child_process';
import {createHmac, randomBytes} from 'node:crypto';
import {once} from 'node:events';
import http from 'node:http';
import {tmpdir} from 'node:os';
import {resolve} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';

// Load the synthetic employees. This refuses a database that is not marked as disposable. It
// leaves a state file in its working directory, so keep that out of the repository.
execFileSync('sh', [resolve('rust/recording/db.sh'), 'reset'], {cwd: tmpdir(), stdio: 'inherit'});

const port = 55437;
const issuer = `http://127.0.0.1:${port}`;
const audience = `${issuer}/mcp/employee`;
const secret = randomBytes(32).toString('hex');
const now = Math.floor(Date.now() / 1000);
const signed = [
  {alg: 'HS256', typ: 'JWT'},
  {sub: 'emp-alice', iss: issuer, aud: audience, scope: 'mcp:employee', iat: now, exp: now + 900},
].map((part) => Buffer.from(JSON.stringify(part)).toString('base64url')).join('.');
const token = `${signed}.${createHmac('sha256', secret).update(signed).digest('base64url')}`;

// The suite cannot send an access token. This adds one and passes everything else on unchanged.
const proxy = http.createServer((request, response) => {
  const {method, url} = request;
  const headers = {...request.headers, authorization: `Bearer ${token}`};
  const upstream = http.request(issuer + url, {method, headers}, (reply) => {
    response.writeHead(reply.statusCode, reply.headers);
    reply.pipe(response);
  });
  // Let the check fail, not this script, so that the suite still reports the rest.
  upstream.on('error', () => response.destroy());
  request.pipe(upstream);
});
proxy.listen(0, '127.0.0.1');
await once(proxy, 'listening');
const endpoint = `http://127.0.0.1:${proxy.address().port}/mcp/employee`;

const suite = async (...args) => {
  const child = spawn('rust/conformance/node_modules/.bin/conformance', args, {stdio: 'inherit'});
  const [code] = await once(child, 'exit');
  return code === 0;
};

// env.sh ends in exec, so killing this process kills the server. Do that however this script ends.
const server = spawn('sh', [
  'rust/recording/env.sh', 'env', `TOKEN_ISSUER=${issuer}`, `TOKEN_AUDIENCE=${audience}`,
  `TOKEN_SECRET=${secret}`, 'rust/app/target/debug/teamstead', 'serve',
], {env: {...process.env, PORT: port}, stdio: ['ignore', 'ignore', 'inherit']});
process.on('exit', () => server.kill());
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => process.exit(1));

for (let tries = 0; !(await fetch(`${issuer}/health`).then((r) => r.ok, () => false)); tries++) {
  if (server.exitCode !== null || tries === 100) throw new Error('The server did not start.');
  await sleep(100);
}
const mcp = await suite('server', '--url', endpoint, '--spec-version', '2025-11-25',
  '--expected-failures', 'rust/conformance/expected-failures.yml', ...process.argv.slice(2));
const oauth = await suite('authorization', '--url', issuer,
  '--scenario', 'authorization-server-metadata-endpoint');
process.exit(mcp && oauth ? 0 : 1);
