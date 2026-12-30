// What the `openboard` command renewed a token to.
//
// A renewable token gets a new secret at each renewal, and using the one
// before a minute or more later revokes the agent. The command keeps the
// current secret in `<config dir>/renewed/`, under a name made from the
// token it was started with. The SDK only reads it: it never renews and never
// writes. Once that file exists the token it replaces is not sent again, so a
// file that is there and cannot be used is an error.

import { createHash } from "node:crypto";
import { open, stat } from "node:fs/promises";
import path from "node:path";

const VERSION = 1;

/** The command's configuration directory, found as it finds it. */
export function configDir(env = process.env, platform = process.platform) {
  if (env.OPENBOARD_CONFIG_DIR) {
    return env.OPENBOARD_CONFIG_DIR;
  }
  if (platform === "win32") {
    return env.APPDATA ? path.join(env.APPDATA, "openboard") : null;
  }
  // The XDG specification says a relative path here is ignored.
  if (env.XDG_CONFIG_HOME && path.isAbsolute(env.XDG_CONFIG_HOME)) {
    return path.join(env.XDG_CONFIG_HOME, "openboard");
  }
  return env.HOME ? path.join(env.HOME, ".config", "openboard") : null;
}

/** Where `token`'s current secret is kept, without the extension, or null. */
export function keptPath(token) {
  const dir = globalThis.process?.env ? configDir() : null;
  if (!dir) {
    return null;
  }
  const name = createHash("sha256").update(token.trim()).digest("hex").slice(0, 32);
  return path.join(dir, "renewed", name);
}

/**
 * No file can be there, so nothing was kept. A directory this user may not
 * even search counts: this user kept nothing in it. A file that is there and
 * cannot be read does not.
 */
async function absent(error, file) {
  if (error?.code === "ENOENT" || error?.code === "ENOTDIR") {
    return true;
  }
  if (error?.code !== "EACCES") {
    return false;
  }
  return stat(file).then(
    () => false,
    (other) => other.code === "EACCES",
  );
}

function failure(code, message, hint) {
  return Object.assign(new Error(message), { code, hint });
}

/** The secret to send now for `token`: the kept one, else `token`. */
export async function currentToken(token) {
  const base = keptPath(token);
  if (!base) {
    return token;
  }
  const file = `${base}.json`;
  let handle;
  let mode;
  let text;
  try {
    handle = await open(file, "r");
    // Checked on the open file, so it is the file that is then read.
    mode = (await handle.stat()).mode & 0o777;
    if (process.platform === "win32" || (mode & 0o077) === 0) {
      text = await handle.readFile("utf8");
    }
  } catch (error) {
    if (await absent(error, file)) {
      return token;
    }
    throw failure("login_file", `cannot read ${file}: ${error.message}`, "check the directory's permissions");
  } finally {
    await handle?.close();
  }
  if (text === undefined) {
    throw failure(
      "insecure_login_file",
      `refusing to use the renewed token file ${file}: its mode is ${mode.toString(8).padStart(4, "0")}, so other users on this machine can access the token in it`,
      "make it readable by its owner only (`chmod 600`); if anyone else may have read it, ask the token's owner to connect this machine again",
    );
  }
  let kept;
  try {
    kept = JSON.parse(text);
  } catch {
    // The parser's message can quote the file, which holds a token.
    kept = null;
  }
  if (kept?.version !== VERSION || typeof kept.token !== "string" || kept.token === "") {
    throw failure(
      "login_file",
      `the renewed token file ${file} is not what this version reads`,
      "upgrade the SDK, or ask the token's owner to connect this machine again",
    );
  }
  return kept.token;
}

/** Whether the command has ever set out to renew `token`. */
export async function renews(token) {
  const base = keptPath(token);
  if (!base) {
    return false;
  }
  return stat(`${base}.lock`).then(
    () => true,
    () => false,
  );
}
