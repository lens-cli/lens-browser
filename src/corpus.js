import fsp from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const CORPUS_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../corpus');

export const CORPUS = Object.freeze([
  { id: 'static', type: 'static', file: 'static.html', path: '/static.html', expect: ['STATIC_TOKEN_1'] },
  { id: 'static-form', type: 'static', file: 'static-form.html', path: '/static-form.html', expect: ['FORM_TOKEN_1'] },
  { id: 'js-xhr', type: 'js-xhr', file: 'js-xhr.html', path: '/js-xhr.html', expect: ['XHR_TOKEN_1'] },
  { id: 'spa', type: 'spa', file: 'spa.html', path: '/spa.html', expect: ['SPA_TOKEN_1'] },
  { id: 'auth', type: 'auth', file: 'auth.html', path: '/auth.html', expect: ['AUTH_TOKEN_1'] },
  { id: 'interaction', type: 'interaction', file: 'interaction.html', path: '/interaction.html', expect: ['INTERACTION_READY_1'] },
]);

const CONTENT_TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
};

export function corpusDir() {
  return CORPUS_DIR;
}

export function startCorpusServer({ root = CORPUS_DIR } = {}) {
  const server = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, 'http://127.0.0.1');
      if (url.pathname === '/api/data.json') {
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
        res.end(JSON.stringify({ token: 'XHR_TOKEN_1' }));
        return;
      }
      if (url.pathname === '/spa/data.json') {
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
        res.end(JSON.stringify({ token: 'SPA_TOKEN_1' }));
        return;
      }
      const safePath = path.normalize(url.pathname).replace(/^([/\\])+/, '');
      const filePath = path.join(root, safePath);
      if (!filePath.startsWith(root)) {
        res.writeHead(403);
        res.end('forbidden');
        return;
      }
      const body = await fsp.readFile(filePath);
      const type = CONTENT_TYPES[path.extname(filePath)] ?? 'application/octet-stream';
      res.writeHead(200, { 'content-type': type });
      res.end(body);
    } catch (err) {
      if (err.code === 'ENOENT') {
        res.writeHead(404);
        res.end('not found');
      } else {
        res.writeHead(500);
        res.end(String(err.message));
      }
    }
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.removeListener('error', reject);
      const { port } = server.address();
      resolve({
        port,
        url: `http://127.0.0.1:${port}`,
        close: () => new Promise((done) => server.close(done)),
      });
    });
  });
}
