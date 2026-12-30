#!/usr/bin/env node
import { DaemonServer } from './daemon-server.js';

const server = new DaemonServer();
try {
  await server.start();
  if (process.connected) {
    process.send({ type: 'daemon_ready', ...server.info() });
  }
  const shutdown = async () => {
    await server.stop().catch(() => {});
    process.exit(0);
  };
  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
} catch (err) {
  if (process.connected) {
    process.send({ type: 'daemon_error', code: err.code, message: err.message });
  }
  console.error(err.message);
  process.exit(1);
}
