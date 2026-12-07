import { existsSync, rmSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

// Chrome's sandbox needs an unprivileged user namespace. Root and most
// containers do not have one, so Chrome refuses to start there; only then
// pass --no-sandbox, and only for these throwaway profiles. Never on a
// normal desktop run, where the sandbox is what keeps a hostile page
// inside the browser.
export function chromeSandboxArgs() {
  const root = typeof process.getuid === "function" && process.getuid() === 0;
  const container = existsSync("/.dockerenv");
  return process.platform === "linux" && (root || container) ? ["--no-sandbox"] : [];
}

// Targets are local figure files by default. A remote URL is only driven
// when the operator explicitly passes --url: a page from the network runs
// arbitrary script in the driven browser, so it is the operator's call.
export function resolveTargetUrl(target, { allowUrl = false } = {}) {
  if (/^https?:/i.test(target)) {
    if (!allowUrl) throw new Error("refusing remote URL target: pass --url to drive a page from the network; local figure files need no flag");
    return target;
  }
  return /^file:/i.test(target) ? target : pathToFileURL(resolve(target)).href;
}

export async function chromePort(chrome, profile) {
  try {
    return await new Promise((done, fail) => {
      let text = "";
      const clean = () => {
        clearTimeout(timer);
        chrome.stderr.off("data", data);
        chrome.off("error", error);
        chrome.off("exit", exited);
      };
      const error = (cause) => {
        clean();
        fail(cause);
      };
      const exited = (code, signal) => error(new Error(`Chrome exited before startup: ${code ?? signal}`));
      const data = (chunk) => {
        text += chunk;
        const match = text.match(/DevTools listening on ws:\/\/[^:]+:(\d+)\//);
        if (match) {
          clean();
          done(Number(match[1]));
        }
      };
      const timer = setTimeout(() => error(new Error("Chrome did not start")), 20000);
      chrome.stderr.on("data", data);
      chrome.on("error", error);
      chrome.on("exit", exited);
    });
  } catch (error) {
    chrome.kill("SIGKILL");
    rmSync(profile, { recursive: true, force: true });
    throw error;
  }
}
