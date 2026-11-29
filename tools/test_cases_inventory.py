#!/usr/bin/env python3
"""Durable feature-inventory integrity tests for the production loader.

Under test is the production entry point ``compat.load_cases()`` with the
real ``tools/cases.json``. The catalog is a closed inventory: 376 unique
feature rows after the six known duplicate IDs were consolidated into one
row per ID, keeping BOTH original assertion legs. These tests pin the
post-consolidation counts, the literal identifiers, and the retained
wire/native references, and they exercise the loader's rejection of a
malformed or duplicate-bearing document.

Negative inputs are written as isolated JSON documents under the assigned
TEMP and bound through ``compat.CASES_FILE``; the real catalog is never
modified by a test and no HTTP API is faked. Standard library only:
``python3 tools/test_cases_inventory.py``.
"""

import json
import os
import shutil
import sys
import tempfile
import traceback
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import compat  # noqa: E402

ASSIGNED_TMP = Path(
    "/mnt/TEMP/workspace/xehentai-rss/tmp/xehentai-pyshape-20261031-f870b8ca")

# The six RPC feature IDs that had one wire-contract row and one focused
# native-test row each; one literal ID per feature is retained.
DUPLICATE_IDS = (
    "rpc.method.unknown",
    "rpc.method.private",
    "rpc.auth.missing",
    "rpc.auth.exact",
    "rpc.http.options",
    "rpc.http.unknown-get",
)
WIRE_SOURCE = "xeHentai/rpc.py do_POST/do_GET wire contract"
NATIVE_SOURCE = "xeHentai/rpc.py unit contract"
RPC_TARGET = "src/rpc/{mod,server}.rs + rss/rpc/handlers.rss"
EXPECTED_UNIQUE_ROWS = 376
EXPECTED_RPC_UNIQUE = 106
EXPECTED_IMPLEMENTED = 355
EXPECTED_DELTA = 21
EXPECTED_UNIMPLEMENTED = 0
CLI_IMPLEMENTED = 30
UPDATE_ROWS = 5


def wire_assertion(case_id):
    return f"{case_id} matches the reference transcript"


def native_assertion(case_id):
    return f"{case_id} passes the focused native test"


def _scratch_base():
    base = Path(os.environ.get("TMPDIR", str(ASSIGNED_TMP / "a4-work")))
    base.mkdir(parents=True, exist_ok=True)
    return base


def _bind_catalog(document):
    """Write an isolated catalog document and bind production CASES_FILE."""
    root = Path(tempfile.mkdtemp(prefix="cases-inventory-",
                                 dir=str(_scratch_base())))
    path = root / "cases.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    previous = compat.CASES_FILE
    compat.CASES_FILE = path
    return previous, root


def _load_error(document):
    """Load `document` through production load_cases; return the raised error."""
    previous, root = _bind_catalog(document)
    try:
        compat.load_cases()
    except compat.CompatError as error:
        return error
    finally:
        compat.CASES_FILE = previous
        shutil.rmtree(root, ignore_errors=True)
    raise AssertionError("load_cases accepted an invalid inventory document")


def _valid_inventory():
    return {
        "version": 1,
        "note": "isolated",
        "cases": [
            {"id": "alpha.case", "suite": "config", "status": "implemented",
             "source": "a", "target": "b", "inputs": [], "assertions": ["x"],
             "delta": None},
            {"id": "beta.case", "suite": "rpc", "status": "delta",
             "source": "c", "target": "d", "inputs": ["i"],
             "assertions": ["y"], "delta": "approved"},
        ],
    }


def _require_error(document, label):
    error = _load_error(document)
    assert isinstance(error, compat.CompatError), (label, error)
    return error


def test_current_catalog_ids_are_unique_and_strict():
    """The real catalog must load with no duplicate and only non-empty str IDs."""
    document = compat.load_cases()
    cases = document["cases"]
    assert isinstance(cases, list), type(cases)
    ids = [row["id"] for row in cases]
    for row in cases:
        assert isinstance(row, dict), row
        assert isinstance(row["id"], str) and row["id"], row
    duplicates = sorted({case_id for case_id in ids if ids.count(case_id) > 1})
    assert not duplicates, f"duplicate feature IDs remain: {duplicates}"
    assert len(cases) == EXPECTED_UNIQUE_ROWS, len(cases)
    assert len(set(ids)) == EXPECTED_UNIQUE_ROWS, len(set(ids))
    rpc_ids = [row["id"] for row in cases if row["suite"] == "rpc"]
    assert len(rpc_ids) == EXPECTED_RPC_UNIQUE, len(rpc_ids)
    assert len(set(rpc_ids)) == EXPECTED_RPC_UNIQUE, len(set(rpc_ids))


def test_speed_deltas_are_explicit_in_the_inventory():
    document = compat.load_cases()
    rows = {row["id"]: row for row in document["cases"]}

    speed = rows["m4.speed.checker"]
    assert speed["status"] == "delta", speed
    assert "delta.speed-window-bytes-over-time" in speed["delta"], speed
    assert "src/worker.rs" in speed["target"], speed
    assert any("cnt-second" in assertion for assertion in speed["assertions"]), speed
    assert compat.SPEED_WINDOW_TRACE[0][0] > 0
    assert compat.SPEED_WINDOW_TRACE[5][0] > 0
    assert compat.SPEED_WINDOW_TRACE[4] == ["reset", 0.0, 0]

    monitor = rows["m4.monitor.slow-windows"]
    assert monitor["status"] == "delta", monitor
    assert "delta.monitor-speed-cleared-on-exit" in monitor["delta"], monitor
    assert any("clears to zero" in assertion for assertion in monitor["assertions"]), monitor
    assert compat.NATIVE_CASE_MAP["monitor"][
        "tests::m4::monitor_sums_worker_speeds_and_clears_the_total_on_exit"
    ] == ["m4.monitor.slow-windows"]


def test_webui_join_delta_is_explicit_in_the_inventory():
    rows = {row["id"]: row for row in compat.load_cases()["cases"]}
    task_list = rows["rpc.listTasks"]
    assert task_list["status"] == "delta", task_list
    assert task_list["delta"].startswith("delta.webui-joinable-task-tags:"), task_list
    assert "meta.tags as []" in task_list["assertions"][0], task_list
    assert "persisted task metadata is unchanged" in task_list["delta"], task_list


def test_webui_task_tags_delta_only_normalizes_absent_to_empty_array():
    oracle = {"result": [{"guid": "g", "state": 1, "meta": {}}]}
    candidate = {"result": [{"guid": "g", "state": 1, "meta": {"tags": []}}]}
    compat.normalize_webui_task_tags(oracle, candidate, "rpc.listTasks.default")
    assert oracle == candidate

    for case_id in ("rpc.getInfo", "rpc.listTasks.invalid"):
        old = {"result": [{"guid": "g", "state": 1, "meta": {}}]}
        compat.normalize_webui_task_tags(old, candidate, case_id)
        assert old != candidate, case_id

    for tags in (None, ["artist:probe"], "not-an-array"):
        old = {"result": [{"guid": "g", "state": 1, "meta": {}}]}
        new = {"result": [{"guid": "g", "state": 1, "meta": {"tags": tags}}]}
        compat.normalize_webui_task_tags(old, new, "rpc.listTasks.default")
        assert old != new, tags

    old = {"result": [{"guid": "g", "state": 1, "meta": {}}]}
    new = {"result": [{"guid": "g", "state": 20, "meta": {"tags": []}}]}
    compat.normalize_webui_task_tags(old, new, "rpc.listTasks.default")
    assert old != new, "a status difference must remain observable"


def test_glype_help_text_delta_is_explicit_in_the_inventory():
    document = compat.load_cases()
    row = {row["id"]: row for row in document["cases"]}["delta.i18n-glype-help-text"]
    assert row["suite"] == "i18n", row
    assert row["status"] == "delta", row
    assert row["delta"].startswith("delta.i18n-glype-help-text:"), row
    assert any("all three locales omit Glype" in assertion for assertion in row["assertions"]), row


def test_six_merged_ids_keep_both_original_legs():
    """Each merged ID is one row retaining the wire and native literals."""
    document = compat.load_cases()
    rows = {row["id"]: [] for row in document["cases"]}
    for row in document["cases"]:
        if row["id"] in rows:
            rows[row["id"]].append(row)
    for case_id in DUPLICATE_IDS:
        matched = rows[case_id]
        assert len(matched) == 1, (case_id, len(matched))
        row = matched[0]
        assert row["suite"] == "rpc", row
        assert row["status"] == "implemented", row
        assert row["delta"] is None, row
        assert row["target"] == RPC_TARGET, row
        assert row["inputs"] == [], row
        assert isinstance(row["source"], str), row
        assert WIRE_SOURCE in row["source"], row["source"]
        assert NATIVE_SOURCE in row["source"], row["source"]
        assert row["source"] == f"{WIRE_SOURCE}; {NATIVE_SOURCE}", row["source"]
        expected = [wire_assertion(case_id), native_assertion(case_id)]
        assert row["assertions"] == expected, row["assertions"]


def test_cli_rows_are_implemented_and_update_rows_are_promoted():
    """The CLI 30 and the five B6 update rows are implemented.

    Promotion happened only after the live oracle/probe/native map and the two
    fresh final-commit rounds passed; the exact five IDs and their per-ID
    assertions are pinned here. Nothing asserted here stands in for B6
    evidence. update.rollback stays absent (the canceled feature).
    """
    document = compat.load_cases()
    rows = [row for row in document["cases"] if row["suite"] == "update"]
    assert len(rows) == UPDATE_ROWS, len(rows)
    assert len({row["id"] for row in rows}) == UPDATE_ROWS, len(rows)
    union = [
        "real RSS decision changes requests and pending files",
        "signed native package is verified and published as one pending envelope",
        "next start validates/preflights the complete candidate and applies it, "
        "with real RSS A/B",
        "a rejected candidate leaves the live tree, applied id and session "
        "unchanged",
    ]
    for row in rows:
        assert row["status"] == "implemented", row
        assert row["delta"], row
        assert "B6" in row["delta"], row
        assert "stays unimplemented" not in row["delta"].lower(), row
        assert "remain pending" not in row["delta"].lower(), row
        for leg in union:
            assert leg in row["assertions"], (row["id"], leg)
        assert len(row["assertions"]) >= 5, row
        assert not any("rollback" in text.lower() for text in row["assertions"]), row
    assert "update.rollback" not in {row["id"] for row in document["cases"]}
    cli_rows = [row for row in document["cases"] if row["suite"] == "cli"]
    assert len(cli_rows) == CLI_IMPLEMENTED, len(cli_rows)
    assert len({row["id"] for row in cli_rows}) == CLI_IMPLEMENTED
    for row in cli_rows:
        assert row["status"] == "implemented", row
        assert row["delta"] is None, row
        assert row["assertions"] and "reference parse_opt" in row["assertions"][0], row
    statuses = {}
    for row in document["cases"]:
        statuses[row["status"]] = statuses.get(row["status"], 0) + 1
    assert statuses.get("implemented") == EXPECTED_IMPLEMENTED, statuses
    assert statuses.get("delta") == EXPECTED_DELTA, statuses
    assert statuses.get("unimplemented", 0) == EXPECTED_UNIMPLEMENTED, statuses


def test_duplicate_id_is_rejected_before_any_case_map():
    document = _valid_inventory()
    document["cases"].append(dict(document["cases"][0]))
    error = _require_error(document, "duplicate")
    message = str(error).lower()
    assert "duplicate" in message, message
    assert "alpha.case" in str(error), message


def test_missing_cases_collection_is_rejected():
    document = _valid_inventory()
    document.pop("cases")
    _require_error(document, "missing cases")


def test_non_list_cases_collection_is_rejected():
    document = _valid_inventory()
    document["cases"] = {"alpha.case": document["cases"][0]}
    _require_error(document, "cases mapping")


def test_non_object_document_is_rejected():
    _require_error([_valid_inventory()["cases"][0]], "top-level list")


def test_non_object_row_is_rejected():
    document = _valid_inventory()
    document["cases"].append("alpha.case")
    _require_error(document, "row string")


def test_missing_id_is_rejected():
    document = _valid_inventory()
    del document["cases"][1]["id"]
    _require_error(document, "missing id")


def test_empty_id_is_rejected():
    document = _valid_inventory()
    document["cases"][1]["id"] = ""
    _require_error(document, "empty id")


def test_non_string_id_is_rejected():
    for value in (7, None, ["alpha"], {"id": "alpha"}, True):
        document = _valid_inventory()
        document["cases"][1]["id"] = value
        _require_error(document, f"non-string id {value!r}")


def test_distinct_inventory_loads_without_changes():
    document = _valid_inventory()
    loaded = _load_document(document)
    assert loaded == document, loaded


def _load_document(document):
    previous, root = _bind_catalog(document)
    try:
        return compat.load_cases()
    finally:
        compat.CASES_FILE = previous
        shutil.rmtree(root, ignore_errors=True)


KNOWN_RPC_NATIVE = (
    "rpc::server::tests::unknown_method_is_404_and_unauthorized_is_403")


def _rpc_required_native_names():
    """Every NATIVE_CASE_MAP rpc name that proves one of the six merged IDs."""
    required = {case_id: [] for case_id in DUPLICATE_IDS}
    for test_name, case_ids in compat.NATIVE_CASE_MAP["rpc"].items():
        for case_id in case_ids:
            if case_id in required:
                required[case_id].append(test_name)
    return required


def _rpc_status_fixture(*, omit=(), non_ok=()):
    """One round of native-observed status data, not a Cargo/HTTP payload."""
    names = {
        test_name
        for names in _rpc_required_native_names().values()
        for test_name in names
    }
    results = {test_name: "ok" for test_name in names if test_name not in omit}
    for test_name in non_ok:
        assert test_name in results, test_name
        results[test_name] = "FAILED"
    return results


def test_rpc_six_merged_ids_require_same_round_mapped_native():
    """A wire-True merged row must fail when its mapped native is absent."""
    cases = {case_id: True for case_id in DUPLICATE_IDS}
    diffs = compat.merge_native_cases(
        "rpc", [{"results": _rpc_status_fixture(omit=(KNOWN_RPC_NATIVE,))}],
        cases)
    assert cases["rpc.auth.missing"] is False, cases
    assert isinstance(diffs, list), diffs
    assert any(KNOWN_RPC_NATIVE in diff and "rpc.auth.missing" in diff
               for diff in diffs), diffs
    # The known name also proves rpc.method.unknown; absence must fail both.
    assert cases["rpc.method.unknown"] is False, cases

    cases = {case_id: True for case_id in DUPLICATE_IDS}
    diffs = compat.merge_native_cases(
        "rpc",
        [{"results": _rpc_status_fixture(
            non_ok=("rpc::tests::auth_requires_exact_literal_token",))}],
        cases)
    assert isinstance(diffs, list), diffs
    assert cases["rpc.auth.exact"] is False, cases
    assert any("rpc.auth.exact" in diff
               and "auth_requires_exact_literal_token" in diff
               for diff in diffs), diffs


def test_rpc_six_merged_ids_pass_only_when_all_mapped_native_ok():
    cases = {case_id: True for case_id in DUPLICATE_IDS}
    diffs = compat.merge_native_cases(
        "rpc", [{"results": _rpc_status_fixture()}], cases)
    assert diffs == [], diffs
    assert all(cases[case_id] is True for case_id in DUPLICATE_IDS), cases

    # A wire leg that already failed is never resurrected by the native leg.
    cases = {case_id: True for case_id in DUPLICATE_IDS}
    cases["rpc.auth.missing"] = False
    diffs = compat.merge_native_cases(
        "rpc", [{"results": _rpc_status_fixture()}], cases)
    assert diffs == [], diffs
    assert cases["rpc.auth.missing"] is False, cases
    assert cases["rpc.method.unknown"] is True, cases

    # Non-RPC merge semantics are unchanged: no extra diffs, mapped row true.
    first_name = sorted(compat.NATIVE_CASE_MAP["download"])[0]
    first_case = compat.NATIVE_CASE_MAP["download"][first_name][0]
    cases = {}
    diffs = compat.merge_native_cases(
        "download", [{"results": {first_name: "ok"}}], cases)
    assert diffs == [], diffs
    assert cases[first_case] is True, cases


def test_rpc_native_filters_select_every_required_mapped_name():
    filters = [argv[-1] for argv in compat.NATIVE_COMMANDS["rpc"]]
    required = _rpc_required_native_names()
    for case_id in DUPLICATE_IDS:
        assert required[case_id], case_id
        for test_name in required[case_id]:
            assert any(filter_text in test_name for filter_text in filters), (
                case_id, test_name)
    assert filters.count(KNOWN_RPC_NATIVE) == 1, filters


def test_monitor_sleep_filters_select_the_mapped_native_cases():
    filters = [argv[-1] for argv in compat.NATIVE_COMMANDS["monitor"]]
    for test_name in (
        "tests::m4::scan_and_download_idle_waits_are_one_second_and_cancelable",
        "tests::m4::task_queue_idle_poll_uses_injected_one_second_sleep",
    ):
        assert compat.NATIVE_CASE_MAP["monitor"][test_name] == [
            "delta.sleep-cancellation"
        ]
        assert any(filter_text in test_name for filter_text in filters), (
            test_name, filters)


def test_config_native_filters_are_exact_for_mapped_integration_cases():
    commands = compat.NATIVE_COMMANDS["config"]
    required = {
        name for name in compat.NATIVE_CASE_MAP["config"]
        if name.startswith("tests::")
    }
    assert "tests::sdk_exports_named_structs_with_option_and_array_fields" in required
    for test_name in required:
        matching = [
            argv for argv in commands
            if len(argv) >= 5 and argv[4] == test_name
            and argv[-2:] == ["--", "--exact"]
        ]
        assert len(matching) == 1, (test_name, matching)
    assert not any(len(argv) >= 5 and argv[4] == "tests::" for argv in commands)


TESTS = [
    test_current_catalog_ids_are_unique_and_strict,
    test_speed_deltas_are_explicit_in_the_inventory,
    test_webui_join_delta_is_explicit_in_the_inventory,
    test_webui_task_tags_delta_only_normalizes_absent_to_empty_array,
    test_glype_help_text_delta_is_explicit_in_the_inventory,
    test_six_merged_ids_keep_both_original_legs,
    test_cli_rows_are_implemented_and_update_rows_are_promoted,
    test_duplicate_id_is_rejected_before_any_case_map,
    test_missing_cases_collection_is_rejected,
    test_non_list_cases_collection_is_rejected,
    test_non_object_document_is_rejected,
    test_non_object_row_is_rejected,
    test_missing_id_is_rejected,
    test_empty_id_is_rejected,
    test_non_string_id_is_rejected,
    test_distinct_inventory_loads_without_changes,
    test_rpc_six_merged_ids_require_same_round_mapped_native,
    test_rpc_six_merged_ids_pass_only_when_all_mapped_native_ok,
    test_rpc_native_filters_select_every_required_mapped_name,
    test_monitor_sleep_filters_select_the_mapped_native_cases,
    test_config_native_filters_are_exact_for_mapped_integration_cases,
]


def main():
    failures = 0
    for test in TESTS:
        try:
            test()
        except Exception:  # noqa: BLE001 - report, keep running
            failures += 1
            print(f"FAIL {test.__name__}")
            traceback.print_exc()
        else:
            print(f"ok {test.__name__}")
    print(f"{len(TESTS) - failures}/{len(TESTS)} passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
