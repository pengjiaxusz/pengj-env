#!/usr/bin/env python3
"""校验 .github/visual-manifest.toml（v2）对 pengj-env-ui 全部主导航页与画廊结构的覆盖完整性。"""

from __future__ import annotations

import pathlib
import re
import sys
import tomllib

MANIFEST_PATH = pathlib.Path(".github/visual-manifest.toml")
STATE_RS_PATH = pathlib.Path("crates/pengj-env-ui/src/state.rs")


def parse_nav_pages(state_source: str) -> set[str]:
    match = re.search(r"pub enum NavPage\s*\{(.*?)\}", state_source, re.S)
    if not match:
        raise ValueError(f"未在 {STATE_RS_PATH} 中找到 pub enum NavPage")
    body = match.group(1)
    variants: set[str] = set()
    for raw_line in body.splitlines():
        line = raw_line.split("//", 1)[0].strip()
        if not line or line.startswith("#"):
            continue
        ident = line.rstrip(",").strip()
        if re.fullmatch(r"[A-Z][A-Za-z0-9_]*", ident):
            variants.add(ident.lower())
    return variants


def validate_manifest(manifest: dict, nav_pages: set[str]) -> list[str]:
    errors: list[str] = []

    if manifest.get("schema_version") != 2:
        errors.append(f"schema_version 必须为 2，当前为 {manifest.get('schema_version')!r}")

    platforms = manifest.get("platforms")
    if not isinstance(platforms, list) or not platforms:
        errors.append("platforms 必须为非空数组")

    boards = manifest.get("visual_boards")
    if not isinstance(boards, list) or not boards:
        errors.append("[[visual_boards]] 不能为空")
        return errors

    board_ids: set[str] = set()
    for idx, board in enumerate(boards):
        bid = str(board.get("id", "")).strip()
        name = str(board.get("name", "")).strip()
        if not bid or not name:
            errors.append(f"visual_boards[{idx}] 缺少 id 或 name")
            continue
        if bid in board_ids:
            errors.append(f"visual_boards 存在重复 id: {bid}")
        board_ids.add(bid)

    surfaces = manifest.get("surfaces")
    if not isinstance(surfaces, list) or not surfaces:
        errors.append("[[surfaces]] 不能为空")
        return errors

    covered_boards: set[str] = set()
    surface_ids: set[str] = set()

    for idx, surface in enumerate(surfaces):
        sid = str(surface.get("id", "")).strip()
        board = str(surface.get("board", "")).strip()
        if not sid:
            errors.append(f"surfaces[{idx}] 缺少 id")
            continue
        if sid in surface_ids:
            errors.append(f"surfaces 存在重复 id: {sid}")
        surface_ids.add(sid)
        if board not in board_ids:
            errors.append(f"surface {sid!r} 引用了未声明的 board: {board!r}")
        else:
            covered_boards.add(board)

        states = surface.get("states") or []
        flows = surface.get("flows") or []
        if not states and not flows:
            errors.append(f"surface {sid!r} 至少需要声明一个 state 或 flow")

        for kind, items in (("state", states), ("flow", flows)):
            for item_idx, item in enumerate(items):
                iid = str(item.get("id", "")).strip()
                script = str(item.get("script", "")).strip()
                if not iid:
                    errors.append(f"surface {sid!r} 的 {kind}[{item_idx}] 缺少 id")
                if not script:
                    errors.append(f"surface {sid!r} 的 {kind} {iid or item_idx!r} 禁止空 script")

    for bid in sorted(board_ids - covered_boards):
        errors.append(f"visual_board {bid!r} 未关联任何 [[surfaces]]")

    missing_pages = sorted(nav_pages - surface_ids)
    for page in missing_pages:
        errors.append(f"核心导航页 {page!r}（来自 {STATE_RS_PATH} 的 NavPage）未在 [[surfaces]] 中登记")

    return errors


def main() -> int:
    if not MANIFEST_PATH.is_file():
        print(f"错误：未找到视觉清单 {MANIFEST_PATH}", file=sys.stderr)
        return 1
    if not STATE_RS_PATH.is_file():
        print(f"错误：未找到页面枚举定义 {STATE_RS_PATH}", file=sys.stderr)
        return 1

    with MANIFEST_PATH.open("rb") as fh:
        manifest = tomllib.load(fh)
    nav_pages = parse_nav_pages(STATE_RS_PATH.read_text(encoding="utf-8"))

    errors = validate_manifest(manifest, nav_pages)
    if errors:
        print("视觉覆盖对账失败：", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    board_count = len(manifest.get("visual_boards", []))
    surface_count = len(manifest.get("surfaces", []))
    print(
        f"视觉覆盖对账通过：{board_count} 个画廊、{surface_count} 个界面，"
        f"已覆盖全部 NavPage 页面 {', '.join(sorted(nav_pages))}。"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
