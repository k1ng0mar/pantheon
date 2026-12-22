#!/usr/bin/env python3
"""Pantheon Camoufox backend shim: long-lived JSON-over-stdio driver.

Protocol
--------
* The first stdin line is the launch-config JSON (headless/os/humanize/
  geoip/proxy/locale/timezone/block_images/block_webrtc/
  fingerprint_preset). It arrives on stdin, never argv: the config
  carries the proxy password, and argv is world-readable via
  ps(1) / /proc/PID/cmdline while the shim runs. An empty or missing
  first line means "defaults" ({}), as argv[1] used to.
* After launching, the shim prints one handshake line:
      {"ready": true}
  or, when the `camoufox` package (or its fetched browser binary) is
  missing:
      {"ready": false, "error": "<human text>", "kind": "missing"}
  and exits non-zero. Pantheon maps `kind == "missing"` to a clean
  "backend unavailable" error with install instructions, never a crash.
* Then it reads one JSON command object per stdin line and writes one
  JSON response object per stdout line:
      command:  {"argv": ["navigate", "https://example.com"]}
      response: {"ok": true, "result": {...}}
                {"ok": false, "error": "...", "stale": true}

Command vocabulary mirrors Pantheon's canonical browser argv (the same
vocabulary the gsd-browser / playwright-cli backends speak), so the
Rust side passes most commands through unchanged:

  navigate <url> | back | forward | reload | snapshot
  click-ref <ref> | hover-ref <ref> | fill-ref <ref> <text>
  click <selector> | type <selector> <text> | press <key>
  eval <js> | viewport --width W --height H
  emulate [--color-scheme S] [--reduced-motion M]
  screenshot [--output P] [--format F] [--full-page] [--quality Q]
  page-source
  close

`snapshot` returns {"version": N, "refs": {"e0": {...}, ...}, "count": N}
with gsd-style `@vN:eM` refs. Refs resolve to live Playwright element
handles held by this process; any navigation bumps the version and
clears them, and resolving a stale ref yields {"stale": true}.

Requires: pip install "camoufox[geoip]" && python -m camoufox fetch
"""

import json
import sys
import traceback

# Candidates for the snapshot enumeration. Keep the list small: every
# handle costs an evaluate round-trip.
VIS_SELECTOR = (
    "a,button,input,select,textarea,summary,label,"
    "[role=button],[role=link],[role=checkbox],[role=radio],"
    "[role=switch],[role=tab],[role=menuitem],[onclick]"
)

# Bound the snapshot so a pathological page cannot flood the model.
MAX_SNAPSHOT_ELEMENTS = 200

INFO_JS = """el => {
  const r = el.getBoundingClientRect();
  const cs = getComputedStyle(el);
  const visible = r.width > 0 && r.height > 0
    && cs.visibility !== 'hidden' && cs.display !== 'none';
  // Never el.value: a password input has no innerText, so its filled
  // value would become the element name and leak into model context.
  const isPassword = (el.getAttribute('type') || '').toLowerCase() === 'password';
  const name = isPassword ? '' : (el.innerText || el.getAttribute('aria-label')
    || el.getAttribute('title') || el.getAttribute('alt')
    || el.getAttribute('placeholder') || '').trim().slice(0, 80);
  return {
    visible,
    name,
    role: el.getAttribute('role') || el.tagName.toLowerCase(),
    type: el.getAttribute('type') || '',
  };
}"""


def respond(payload):
    sys.stdout.write(json.dumps(payload, default=str) + "\n")
    sys.stdout.flush()


def fail(message, stale=False):
    out = {"ok": false, "error": message}
    if stale:
        out["stale"] = True
    respond(out)


def flag(argv, name):
    try:
        i = argv.index(name)
    except ValueError:
        return None
    return argv[i + 1] if i + 1 < len(argv) else None


class Shim:
    def __init__(self, page):
        self.page = page
        self.version = 0
        self.refs = {}  # "@vN:eM" -> element handle

    def bump(self):
        self.version += 1
        self.refs = {}

    def snapshot(self):
        self.bump()
        refs = {}
        try:
            handles = self.page.query_selector_all(VIS_SELECTOR)
        except Exception as e:  # noqa: BLE001 - surfaced as command error
            return {"ok": False, "error": f"snapshot failed: {e}"}
        n = 0
        for h in handles:
            if n >= MAX_SNAPSHOT_ELEMENTS:
                break
            try:
                info = h.evaluate(INFO_JS)
            except Exception:  # noqa: BLE001 - stale/detached handle
                continue
            if not info.get("visible"):
                continue
            ref = f"@v{self.version}:e{n}"
            self.refs[ref] = h
            refs[f"e{n}"] = {
                "ref": ref,
                "role": info.get("role", ""),
                "name": info.get("name", ""),
                "type": info.get("type", ""),
            }
            n += 1
        return {
            "ok": True,
            "result": {"version": self.version, "refs": refs, "count": n, "url": self.page.url},
        }

    def resolve(self, ref):
        handle = self.refs.get(ref)
        if handle is None:
            v = ref.split(":")[0] if ref.startswith("@v") else "?"
            return None, (
                f"ref {ref} is stale (snapshot v{v}, current v{self.version}): "
                "take a fresh snapshot"
            )
        return handle, None

    def run(self, argv):
        cmd = argv[0] if argv else ""
        page = self.page
        try:
            if cmd == "navigate":
                page.goto(argv[1], wait_until="domcontentloaded", timeout=30000)
                self.bump()
                return {"ok": True, "result": {"title": page.title(), "url": page.url}}
            if cmd == "back":
                page.go_back(wait_until="domcontentloaded", timeout=30000)
                self.bump()
                return {"ok": True, "result": {"url": page.url}}
            if cmd == "forward":
                page.go_forward(wait_until="domcontentloaded", timeout=30000)
                self.bump()
                return {"ok": True, "result": {"url": page.url}}
            if cmd == "reload":
                page.reload(wait_until="domcontentloaded", timeout=30000)
                self.bump()
                return {"ok": True, "result": {"url": page.url}}
            if cmd == "snapshot":
                return self.snapshot()
            if cmd in ("click-ref", "hover-ref", "fill-ref"):
                handle, err = self.resolve(argv[1] if len(argv) > 1 else "")
                if err:
                    return {"ok": False, "error": err, "stale": True}
                if cmd == "click-ref":
                    handle.click(timeout=15000)
                elif cmd == "hover-ref":
                    handle.hover(timeout=15000)
                else:
                    handle.fill(argv[2] if len(argv) > 2 else "", timeout=15000)
                return {"ok": True, "result": {"ok": True, "url": page.url}}
            if cmd == "click":
                page.click(argv[1], timeout=15000)
                return {"ok": True, "result": {"ok": True}}
            if cmd == "type":
                page.fill(argv[1], argv[2] if len(argv) > 2 else "", timeout=15000)
                return {"ok": True, "result": {"ok": True}}
            if cmd == "press":
                page.keyboard.press(argv[1] if len(argv) > 1 else "Enter")
                return {"ok": True, "result": {"ok": True}}
            if cmd == "eval":
                result = page.evaluate(argv[1] if len(argv) > 1 else "null")
                return {"ok": True, "result": result}
            if cmd == "viewport":
                width = flag(argv, "--width")
                height = flag(argv, "--height")
                if not width or not height:
                    return {"ok": False, "error": "viewport needs --width and --height"}
                if flag(argv, "--device-scale-factor") or "--mobile" in argv:
                    return {"ok": False, "error": "viewport --device-scale-factor/--mobile unsupported on camofox backend"}
                page.set_viewport_size({"width": int(width), "height": int(height)})
                return {"ok": True, "result": {"ok": True, "width": int(width), "height": int(height)}}
            if cmd == "emulate":
                kwargs = {}
                scheme = flag(argv, "--color-scheme")
                if scheme:
                    kwargs["color_scheme"] = scheme
                motion = flag(argv, "--reduced-motion")
                if motion:
                    kwargs["reduced_motion"] = motion
                if flag(argv, "--user-agent") or flag(argv, "--locale") or flag(argv, "--timezone"):
                    return {"ok": False, "error": "emulate --user-agent/--locale/--timezone unsupported on camofox backend (set at launch in [browser.camofox])"}
                if not kwargs:
                    return {"ok": False, "error": "emulate needs --color-scheme and/or --reduced-motion on camofox backend"}
                page.emulate_media(**kwargs)
                return {"ok": True, "result": {"ok": True}}
            if cmd == "screenshot":
                path = flag(argv, "--output") or "screenshot.png"
                fmt = (flag(argv, "--format") or "png").lower()
                # Playwright-Python only supports png/jpeg.
                shot_type = "jpeg" if fmt in ("jpeg", "jpg") else "png"
                kwargs = {"path": path, "type": shot_type, "full_page": "--full-page" in argv}
                quality = flag(argv, "--quality")
                if quality and shot_type == "jpeg":
                    kwargs["quality"] = int(quality)
                page.screenshot(**kwargs)
                return {"ok": True, "result": {"path": path, "format": shot_type}}
            if cmd == "page-source":
                return {"ok": True, "result": {"html": page.content()}}
            if cmd == "close":
                return {"ok": True, "result": {"ok": True}, "close": True}
            return {"ok": False, "error": f"unsupported command: {cmd!r}"}
        except Exception as e:  # noqa: BLE001 - every failure is a response
            return {"ok": False, "error": f"{cmd} failed: {e}"}


def launch_kwargs(cfg):
    kwargs = {}
    headless = cfg.get("headless", True)
    # "virtual" = Xvfb wrapper on Linux (needs xvfb installed).
    kwargs["headless"] = headless
    if cfg.get("os"):
        kwargs["os"] = cfg["os"]
    humanize = cfg.get("humanize")
    if humanize is not None:
        if humanize is True:
            kwargs["humanize"] = True
        elif humanize is False:
            kwargs["humanize"] = False
        else:
            secs = float(humanize)
            kwargs["humanize"] = secs if secs > 0 else False
    if cfg.get("geoip"):
        kwargs["geoip"] = True
    if cfg.get("locale"):
        kwargs["locale"] = cfg["locale"]
    if cfg.get("timezone"):
        kwargs["timezone"] = cfg["timezone"]
    proxy = cfg.get("proxy")
    if proxy and proxy.get("server"):
        p = {"server": proxy["server"]}
        if proxy.get("username"):
            p["username"] = proxy["username"]
        if proxy.get("password"):
            p["password"] = proxy["password"]
        kwargs["proxy"] = p
    if cfg.get("block_images"):
        kwargs["block_images"] = True
    if cfg.get("block_webrtc"):
        kwargs["block_webrtc"] = True
    if cfg.get("fingerprint_preset", True):
        kwargs["fingerprint_preset"] = True
    return kwargs


def missing_exit(message):
    respond({"ready": False, "error": message, "kind": "missing"})
    sys.exit(3)


_DNS_BLOCK_CACHE = {}


def _host_is_blocked(host):
    """True when host is a metadata name or resolves to a link-local /
    metadata address. Mirrors the Rust navigate guard for redirects."""
    import ipaddress
    import socket

    name = host.rstrip(".").lower()
    if not name:
        return True
    if name in ("metadata.google.internal", "metadata", "instance-data"):
        return True
    try:
        ip = ipaddress.ip_address(name)
        if ip.version == 4:
            return ip.is_link_local
        if ip.is_link_local or ip == ipaddress.ip_address("fd00:ec2::254"):
            return True
        mapped = getattr(ip, "ipv4_mapped", None)
        return mapped is not None and mapped.is_link_local
    except ValueError:
        pass
    cached = _DNS_BLOCK_CACHE.get(name)
    if cached is not None:
        return cached
    blocked = False
    try:
        for info in socket.getaddrinfo(name, None):
            addr = info[4][0]
            try:
                ip = ipaddress.ip_address(addr.split("%")[0])
            except ValueError:
                continue
            if ip.version == 4 and ip.is_link_local:
                blocked = True
                break
            if ip.version == 6 and (
                ip.is_link_local or ip == ipaddress.ip_address("fd00:ec2::254")
            ):
                blocked = True
                break
            mapped = getattr(ip, "ipv4_mapped", None)
            if mapped is not None and mapped.is_link_local:
                blocked = True
                break
    except OSError:
        blocked = False
    _DNS_BLOCK_CACHE[name] = blocked
    return blocked


def _url_is_blocked(url):
    from urllib.parse import urlsplit

    try:
        parts = urlsplit(url)
        scheme = (parts.scheme or "").lower()
        if scheme not in ("http", "https"):
            return True
        return _host_is_blocked(parts.hostname or "")
    except Exception:  # noqa: BLE001 - unparseable URL is refused
        return True


def _install_route_guard(page):
    def guard(route):
        try:
            if _url_is_blocked(route.request.url):
                route.abort()
            else:
                route.continue_()
        except Exception:  # noqa: BLE001 - never wedge the event loop
            try:
                route.abort()
            except Exception:
                pass

    try:
        page.route("**/*", guard)
    except Exception:  # noqa: BLE001 - routing is best-effort on old builds
        pass


def main():
    # Launch config is the first stdin line, not argv[1]: argv is
    # world-readable while this process runs, and the config carries
    # the proxy password. The command loop below reads the remaining
    # stdin lines, so consuming exactly one line here is safe.
    try:
        first = sys.stdin.readline()
        cfg = json.loads(first) if first.strip() else {}
    except Exception as e:  # noqa: BLE001 - bad config line is fatal
        sys.stderr.write(f"camofox shim: bad launch config: {e}\n")
        sys.exit(2)

    try:
        from camoufox.sync_api import Camoufox
    except ImportError:
        missing_exit(
            "the `camoufox` Python package is not installed. "
            'Install it with `pip install "camoufox[geoip]"` '
            "then fetch the browser with `python -m camoufox fetch`."
        )

    try:
        launcher = Camoufox(**launch_kwargs(cfg))
        browser = launcher.__enter__()
    except Exception as e:  # noqa: BLE001 - launch failure text decides kind
        text = f"{type(e).__name__}: {e}"
        if "fetch" in text.lower() or "not found" in text.lower():
            missing_exit(
                "Camoufox's browser binary is missing. "
                "Run `python -m camoufox fetch` to download it (~150MB). "
                f"Detail: {text}"
            )
        sys.stderr.write(f"camofox shim: launch failed: {text}\n")
        traceback.print_exc()
        sys.exit(2)

    try:
        page = browser.new_page()
    except Exception as e:  # noqa: BLE001
        sys.stderr.write(f"camofox shim: new_page failed: {e}\n")
        sys.exit(2)

    _install_route_guard(page)

    respond({"ready": True})
    shim = Shim(page)
    try:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                cmd = json.loads(line)
            except json.JSONDecodeError as e:
                fail(f"bad command JSON: {e}")
                continue
            argv = cmd.get("argv", [])
            if not isinstance(argv, list):
                fail("command must carry an 'argv' list")
                continue
            try:
                out = shim.run([str(a) for a in argv])
            except Exception as e:  # noqa: BLE001 - never let one command kill the loop
                fail(f"command crashed: {e}")
                continue
            respond({"ok": out.get("ok", False),
                     **{k: v for k, v in out.items() if k != "ok"}})
            if out.get("close"):
                break
    finally:
        try:
            launcher.__exit__(None, None, None)
        except Exception:  # noqa: BLE001 - best effort on shutdown
            pass


if __name__ == "__main__":
    main()
