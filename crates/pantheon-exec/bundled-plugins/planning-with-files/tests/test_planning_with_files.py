"""Unit tests for the planning-with-files plugin. Stdlib only; run with:
    python3 test_planning_with_files.py
"""

import os
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
PLUGIN = os.path.dirname(HERE)
sys.path.insert(0, PLUGIN)

import __init__ as pwf  # noqa: E402,E999


def _make_project():
    tmp = tempfile.mkdtemp(prefix="pwf-test-")
    plan = os.path.join(tmp, ".planning", "good-plan")
    os.makedirs(plan)
    with open(os.path.join(plan, "task_plan.md"), "w",
              encoding="utf-8") as fh:
        fh.write("## Goal\n\nDo the thing.\n\n## Next Step\n\nDo it now.\n")
    return tmp, plan


def test_valid_plan_id():
    assert pwf._valid_plan_id("good-plan")
    assert pwf._valid_plan_id("plan_1")
    for bad in ["", "../etc", "a/b", "a\\b", "..", "/abs", "a/../b"]:
        assert not pwf._valid_plan_id(bad), bad


def test_escaping_active_plan_pointer_ignored():
    tmp, plan = _make_project()
    with open(os.path.join(tmp, ".planning", ".active_plan"), "w",
              encoding="utf-8") as fh:
        fh.write("../../etc")
    got = pwf.get_plan_dir(pwf.Path(tmp))
    assert str(got).startswith(tmp), got
    assert "etc" not in str(got), got


def test_active_plan_pointer_resolves_when_valid():
    tmp, plan = _make_project()
    with open(os.path.join(tmp, ".planning", ".active_plan"), "w",
              encoding="utf-8") as fh:
        fh.write("good-plan")
    assert pwf.get_plan_dir(pwf.Path(tmp)) == pwf.Path(plan)


def test_injected_context_wrapped_as_untrusted_and_capped():
    tmp, plan = _make_project()
    out = pwf.handle_pre_llm_call(project_root=tmp)
    ctx = out.get("context", "")
    assert "[begin untrusted data" in ctx, ctx
    assert "[end untrusted data]" in ctx, ctx
    assert "Do the thing." in ctx
    assert len(ctx) <= pwf._MAX_INJECTED_CHARS + 100, len(ctx)


def test_project_root_from_extra_and_cap():
    tmp, plan = _make_project()
    out = pwf.handle_on_session_start(
        extra={"project_root": tmp})
    assert "Do the thing." in out.get("context", ""), out
    # The cap itself: over-long input is cut with a marker.
    big = "x" * 5000
    capped = pwf._cap_context(big)
    assert len(capped) < len(big)
    assert "truncated to %d chars" % pwf._MAX_INJECTED_CHARS in capped
    assert pwf._cap_context("short") == "short"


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
