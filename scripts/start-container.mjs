import { spawn } from 'node:child_process';

const running = new Set();
let stopping = false;

function stop(exitCode) {
  if (stopping) return;
  stopping = true;
  process.exitCode = exitCode;
  for (const child of running) child.kill('SIGTERM');
  setTimeout(() => {
    for (const child of running) child.kill('SIGKILL');
  }, 8000).unref();
}

function start(label, executable, args, env, uid) {
  const child = spawn(executable, args, { env, uid, gid: uid, stdio: 'inherit' });
  running.add(child);
  child.once('error', () => {
    console.error(`${label} could not start`);
    stop(1);
  });
  child.once('close', () => {
    running.delete(child);
    if (!stopping) {
      console.error(`${label} stopped unexpectedly`);
      stop(1);
    }
  });
}

process.on('SIGTERM', () => stop(0));
process.on('SIGINT', () => stop(0));
const {
  DATABASE_URL,
  FORGE_BOOTSTRAP_SECRET,
  FORGE_RELEASES_DIR,
  TELEGRAM_BOT_TOKEN,
  TELEGRAM_TEAM_CHAT_ID,
  TELEGRAM_ADMIN_CHAT_ID,
  FORGE_PUBLIC_URL,
  ...webEnv
} = process.env;
start('FlowState API', '/usr/local/bin/forge-server', [], {
  PATH: process.env.PATH,
  ...(DATABASE_URL === undefined ? {} : { DATABASE_URL }),
  ...(FORGE_BOOTSTRAP_SECRET === undefined ? {} : { FORGE_BOOTSTRAP_SECRET }),
  ...(FORGE_RELEASES_DIR === undefined ? {} : { FORGE_RELEASES_DIR }),
  ...(TELEGRAM_BOT_TOKEN === undefined ? {} : { TELEGRAM_BOT_TOKEN }),
  ...(TELEGRAM_TEAM_CHAT_ID === undefined ? {} : { TELEGRAM_TEAM_CHAT_ID }),
  ...(TELEGRAM_ADMIN_CHAT_ID === undefined ? {} : { TELEGRAM_ADMIN_CHAT_ID }),
  ...(FORGE_PUBLIC_URL === undefined ? {} : { FORGE_PUBLIC_URL }),
  FORGE_BIND: '127.0.0.1:8080',
}, 1001);
start('FlowState web', process.execPath, ['server.js'], {
  ...webEnv,
  HOSTNAME: '0.0.0.0',
  PORT: '3000',
}, 1000);
