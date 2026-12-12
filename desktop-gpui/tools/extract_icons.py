#!/usr/bin/env python3
"""Extract the Dioxus `IconType` SVGs into GPUI assets.

Reads `../desktop/src/components/icon.rs`, writes one SVG per icon to
`assets/icons/`, and regenerates `src/icons_data.rs` and
`src/components/icon.rs`.

Run from the repository root or from `desktop-gpui/`:

    python3 desktop-gpui/tools/extract_icons.py
"""

from __future__ import annotations

import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parents[1]
SOURCE = ROOT.parent / "desktop" / "src" / "components" / "icon.rs"
ICON_DIR = ROOT / "assets" / "icons"


def kebab(name: str) -> str:
    return re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower()


def extract() -> list[tuple[str, str]]:
    source = SOURCE.read_text()

    enum_block = re.search(r"pub enum IconType \{(.*?)\n\}", source, re.S)
    if not enum_block:
        raise SystemExit(f"could not find IconType in {SOURCE}")
    variants = re.findall(r"^\s*([A-Z][A-Za-z0-9]+),", enum_block.group(1), re.M)

    arms = dict(
        re.findall(r"IconType::(\w+)\s*=>\s*\{\s*r#\"(.*?)\"#", source, re.S)
    )
    for match in re.finditer(
        r"IconType::(\w+)\s*=>\s*r#\"(.*?)\"#", source, re.S
    ):
        arms.setdefault(match.group(1), match.group(2))

    ICON_DIR.mkdir(parents=True, exist_ok=True)

    extracted: list[tuple[str, str]] = []
    for variant in variants:
        svg = arms.get(variant)
        if svg is None:
            # DeviceUnknown maps to an empty string in the Dioxus renderer.
            # Reuse the generic desktop glyph until a dedicated one is drawn.
            fallback = ICON_DIR / "desktop.svg"
            svg = fallback.read_text() if fallback.exists() else ""
            if not svg:
                continue
        filename = f"{kebab(variant)}.svg"
        (ICON_DIR / filename).write_text(svg.rstrip("\n") + "\n")
        extracted.append((variant, filename))

    return extracted


def write_icons_data(icons: list[tuple[str, str]]) -> None:
    lines = [
        "// @generated from desktop/src/components/icon.rs by tools/extract_icons.py",
        "",
        "pub static ICONS: &[(&str, &[u8])] = &[",
    ]
    for _, filename in icons:
        lines.append(
            f'    ("icons/{filename}", include_bytes!("../assets/icons/{filename}")),'
        )
    lines.append("];")
    (ROOT / "src" / "icons_data.rs").write_text("\n".join(lines) + "\n")


def write_icon_module(icons: list[tuple[str, str]]) -> None:
    lines = [
        "// @generated from desktop/src/components/icon.rs by tools/extract_icons.py",
        "#![allow(dead_code)]",
        "use gpui::{Hsla, IntoElement, SharedString, Styled, px, svg};",
        "",
        "/// All icons shipped with the app. Paths point at embedded SVG assets.",
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]",
        "pub enum IconName {",
    ]
    lines.extend(f"    {variant}," for variant, _ in icons)
    lines.extend(
        [
            "}",
            "",
            "impl IconName {",
            "    pub fn path(self) -> &'static str {",
            "        match self {",
        ]
    )
    lines.extend(
        f'            IconName::{variant} => "icons/{filename}",'
        for variant, filename in icons
    )
    lines.extend(
        [
            "        }",
            "    }",
            "}",
            "",
            "pub fn icon(name: IconName, size: f32, color: impl Into<Hsla>) -> impl IntoElement {",
            "    svg()",
            "        .path(SharedString::from(name.path()))",
            "        .flex_none()",
            "        .size(px(size))",
            "        .text_color(color.into())",
            "}",
        ]
    )
    (ROOT / "src" / "components" / "icon.rs").write_text("\n".join(lines) + "\n")


def main() -> None:
    icons = extract()
    write_icons_data(icons)
    write_icon_module(icons)
    print(f"extracted {len(icons)} icons")


if __name__ == "__main__":
    main()
