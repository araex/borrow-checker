#!/usr/bin/env python3
"""Pixel/OCR helpers and the on-device acceptance runner for emulator-5570.

The runner intentionally uses pixels rather than an accessibility tree: Slint's
Android backend does not expose one. Every lookup starts with a fresh screencap.
"""

from __future__ import annotations

import argparse
from decimal import Decimal
import csv
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import unicodedata
from dataclasses import dataclass
from difflib import SequenceMatcher
from pathlib import Path
from typing import Callable, Iterable, Optional

import numpy as np
from PIL import Image, ImageEnhance, ImageOps

SERIAL = "emulator-5570"
PACKAGE = "dev.borrowchecker.poc"
ACTIVITY = "android.app.NativeActivity"
ADB = os.environ.get("ADB") or str(
    Path.home() / "Library/Android/sdk/platform-tools/adb"
)
TESSERACT = os.environ.get("TESSERACT", "/opt/homebrew/bin/tesseract")

ANA = "11111111-1111-4111-8111-111111111111"
BO = "22222222-2222-4222-8222-222222222222"
TRIP = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
OTHER = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
SEEDED_EXPENSE = "cccccccc-cccc-4ccc-8ccc-cccccccccccc"

POSITIVE = "#5BC5A7"
NEGATIVE = "#FF6B57"
WARNING_INK = "#FFB4AB"
DISABLED_INK = "#696C6F"
SELECTION_INK = "#2C80A6"
SHEET = "#23272D"
CARD = "#1B1E22"

# Normalized xyxy regions. They keep OCR away from status bar, keyboard and
# repeated underlying controls when a sheet is open.
APP_BAR = (0.01, 0.04, 0.99, 0.16)
APP_BAR_LEFT = (0.01, 0.04, 0.60, 0.18)
# Tight title crop excludes the focus ring and action icons after navigation.
APP_BAR_TITLE = (0.02, 0.10, 0.60, 0.13)
APP_BAR_RIGHT = (0.68, 0.04, 0.99, 0.18)
AMOUNT_FIELD = (0.02, 0.14, 0.98, 0.30)
AMOUNT_LABEL = (60, 400, 500, 470)
DESCRIPTION_FIELD = (0.02, 0.27, 0.98, 0.40)
MODE_FIELD = (0.02, 0.40, 0.65, 0.56)
TABS = (40, 960, 1040, 1120)
# Absolute crops are intentional: the supplied AVD is fixed at 1080x2340 and
# the selected green tab needs a tight crop for reliable OCR.
EXPENSES_TAB = (60, 980, 360, 1100)
BALANCES_TAB = (360, 980, 720, 1100)
ACTIVITY_TAB = (720, 980, 1020, 1100)
SHEET_BOTTOM = (0.01, 0.55, 0.99, 0.99)
SHEET_TITLE = (0.01, 0.44, 0.99, 0.60)
CONTENT_BOTTOM = (0.02, 0.46, 0.98, 0.94)
FAB_REGION = (0.70, 0.78, 0.99, 0.98)
WARN_REGION = (0.79, 0.04, 0.99, 0.18)
BACK_REGION = (0.02, 0.04, 0.25, 0.18)
SETTINGS_BACK = (0.02, 0.04, 0.25, 0.15)
REVIEW_ACTIONS = (0.03, 0.50, 0.97, 0.90)
REVIEW_CONFLICT_BUTTON = (150, 770, 930, 865)
GROUP_NAME_FIELD = (0.02, 0.14, 0.98, 0.32)
GROUP_FORM = (0.02, 0.14, 0.98, 0.94)
HOME_MEMBERS = (0.40, 0.19, 0.75, 0.22)
EQUAL_CHIPS = (0.02, 0.50, 0.98, 0.82)
SETTINGS_CONTENT = (0.02, 0.14, 0.98, 0.94)
SETTINGS_MEMBERS = (0.18, 0.40, 0.85, 0.75)
SETTINGS_RENAME = (0.60, 0.20, 0.98, 0.30)
RENAME_FIELD = (0.02, 0.16, 0.98, 0.25)
SHEET_FULL = (0.01, 0.44, 0.99, 0.99)
ADD_MEMBER_SHEET = (0.01, 0.24, 0.99, 0.99)
EMPTY_GROUP_CTA = (0.02, 0.30, 0.98, 0.44)
SELF_CHIP = (0.02, 0.36, 0.36, 0.46)


class E2EFailure(AssertionError):
    pass


class NoMatch(E2EFailure):
    pass


class AmbiguousMatch(E2EFailure):
    pass


@dataclass(frozen=True)
class Point:
    x: float
    y: float


@dataclass
class Cluster:
    centroid: Point
    bbox: tuple[int, int, int, int]
    area: int


@dataclass
class Word:
    text: str
    confidence: float
    bbox: tuple[int, int, int, int]

    @property
    def centroid(self) -> Point:
        left, top, right, bottom = self.bbox
        return Point((left + right) / 2, (top + bottom) / 2)


@dataclass
class TextLine:
    text: str
    words: list[Word]
    bbox: tuple[int, int, int, int]

    @property
    def centroid(self) -> Point:
        left, top, right, bottom = self.bbox
        return Point((left + right) / 2, (top + bottom) / 2)


@dataclass
class TextMatch:
    text: str
    centroid: Point
    bbox: tuple[int, int, int, int]
    score: float


def adb(*args: str, stdin: Optional[bytes] = None, check: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(
        [ADB, "-s", SERIAL, *args],
        input=stdin,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if check and result.returncode:
        raise E2EFailure(
            f"adb {' '.join(args)} exited {result.returncode}: "
            f"{result.stderr.decode(errors='replace').strip()}"
        )
    return result


def root_adb(*args: str, stdin: Optional[bytes] = None, check: bool = True) -> subprocess.CompletedProcess:
    return adb("shell", "su", "0", *args, stdin=stdin, check=check)


def screencap(path: Optional[Path] = None) -> Image.Image:
    """Capture a fresh PNG from the one permitted emulator."""
    result = adb("exec-out", "screencap", "-p")
    image = Image.open(io.BytesIO(result.stdout)).convert("RGB")
    if path is not None:
        path.parent.mkdir(parents=True, exist_ok=True)
        image.save(path)
    return image


def load_image(source) -> Image.Image:
    if isinstance(source, Image.Image):
        return source.convert("RGB")
    return Image.open(source).convert("RGB")


def hex_rgb(value: str) -> tuple[int, int, int]:
    value = value.lstrip("#")
    if len(value) != 6:
        raise ValueError(f"expected RRGGBB color, got {value!r}")
    return tuple(int(value[i : i + 2], 16) for i in (0, 2, 4))


def crop_region(image: Image.Image, region: Optional[tuple]) -> tuple[Image.Image, int, int]:
    if region is None:
        return image, 0, 0
    if len(region) != 4:
        raise ValueError("region must be normalized xyxy or absolute xyxy")
    left, top, right, bottom = region
    if all(0 <= float(v) <= 1 for v in region):
        left, top = int(left * image.width), int(top * image.height)
        right, bottom = int(right * image.width), int(bottom * image.height)
    else:
        left, top, right, bottom = map(int, region)
    left, top = max(0, left), max(0, top)
    right, bottom = min(image.width, right), min(image.height, bottom)
    if right <= left or bottom <= top:
        raise ValueError(f"empty region {region} for image {image.size}")
    return image.crop((left, top, right, bottom)), left, top


def color_clusters(
    source,
    color: str,
    tolerance: int = 12,
    region: Optional[tuple] = None,
    min_area: int = 8,
) -> list[Cluster]:
    """Return 4-connected color runs, merged across rows, sorted by area.

    Per-channel tolerance includes antialiased edges while exact token
    interiors remain dominant. The run-based union find avoids a slow Python
    loop over every pixel in a 1080x2340 screencap.
    """
    image = load_image(source)
    crop, offset_x, offset_y = crop_region(image, region)
    pixels = np.asarray(crop, dtype=np.int16)
    target = np.asarray(hex_rgb(color), dtype=np.int16)
    mask = np.max(np.abs(pixels - target), axis=2) <= tolerance

    # Each run is [start x, end x inclusive, y, label].
    runs: list[list[int]] = []
    previous: list[int] = []
    parents: list[int] = []

    def label() -> int:
        parents.append(len(parents))
        return len(parents) - 1

    def find(a: int) -> int:
        while parents[a] != a:
            parents[a] = parents[parents[a]]
            a = parents[a]
        return a

    def union(a: int, b: int) -> None:
        a, b = find(a), find(b)
        if a != b:
            parents[b] = a

    for y in range(mask.shape[0]):
        xs = np.flatnonzero(mask[y])
        current: list[int] = []
        if xs.size:
            splits = np.flatnonzero(np.diff(xs) > 1) + 1
            starts = np.concatenate((xs[:1], xs[splits]))
            ends = np.concatenate((xs[splits - 1], xs[-1:]))
            p = 0
            for start, end in zip(starts.tolist(), ends.tolist()):
                while p < len(previous) and runs[previous[p]][1] < start:
                    p += 1
                q = p
                while q < len(previous) and runs[previous[q]][0] <= end:
                    q += 1
                run_label = label()
                for old_index in previous[p:q]:
                    union(run_label, runs[old_index][3])
                current.append(len(runs))
                runs.append([start, end, y, run_label])
        previous = current

    groups: dict[int, dict] = {}
    for start, end, y, run_label in runs:
        root = find(run_label)
        length = end - start + 1
        group = groups.setdefault(
            root,
            {"area": 0, "sx": 0.0, "sy": 0.0, "bbox": [start, y, end, y]},
        )
        group["area"] += length
        group["sx"] += length * (start + end - 1) / 2
        group["sy"] += length * y
        bbox = group["bbox"]
        bbox[0] = min(bbox[0], start)
        bbox[1] = min(bbox[1], y)
        bbox[2] = max(bbox[2], end)
        bbox[3] = max(bbox[3], y)

    clusters = []
    for group in groups.values():
        if group["area"] < min_area:
            continue
        left, top, right, bottom = group["bbox"]
        clusters.append(
            Cluster(
                centroid=Point(
                    offset_x + group["sx"] / group["area"],
                    offset_y + group["sy"] / group["area"],
                ),
                bbox=(offset_x + left, offset_y + top, offset_x + right + 1, offset_y + bottom + 1),
                area=group["area"],
            )
        )
    return sorted(clusters, key=lambda cluster: cluster.area, reverse=True)


def find_color(
    source,
    color: str,
    tolerance: int = 12,
    region: Optional[tuple] = None,
    min_area: int = 8,
    combine: bool = False,
) -> Cluster:
    clusters = color_clusters(source, color, tolerance, region, min_area)
    if not clusters:
        raise NoMatch(f"no {color} cluster (tolerance={tolerance}, min_area={min_area}) in {region}")
    if len(clusters) > 1 and not combine:
        raise AmbiguousMatch(
            f"ambiguous {color}: {len(clusters)} clusters in {region}: "
            + ", ".join(f"area={c.area} at {c.centroid}" for c in clusters[:6])
        )
    if len(clusters) == 1:
        return clusters[0]
    area = sum(cluster.area for cluster in clusters)
    return Cluster(
        centroid=Point(
            sum(c.centroid.x * c.area for c in clusters) / area,
            sum(c.centroid.y * c.area for c in clusters) / area,
        ),
        bbox=(
            min(c.bbox[0] for c in clusters),
            min(c.bbox[1] for c in clusters),
            max(c.bbox[2] for c in clusters),
            max(c.bbox[3] for c in clusters),
        ),
        area=area,
    )


def ocr_words(source, region: Optional[tuple] = None, scale: int = 2, psm: int = 11, dark_binary: bool = False) -> list[Word]:
    """OCR inverted, upscaled pixels through tesseract TSV.

    dark_binary is a fallback for filled buttons with dark ink on a light/green
    fill; normal dark screens always use the inverted pass first.
    """
    image = load_image(source)
    crop, offset_x, offset_y = crop_region(image, region)
    if dark_binary:
        pixels = np.asarray(crop, dtype=np.int16)
        luminance = np.mean(pixels, axis=2)
        gray = Image.fromarray(np.where(luminance < 120, 0, 255).astype(np.uint8))
    else:
        gray = ImageOps.invert(ImageOps.grayscale(crop))
        # A cutoff autocontrast erases small, disabled labels on a dark background.
        gray = ImageEnhance.Contrast(gray).enhance(1.5)
    gray = gray.resize((crop.width * scale, crop.height * scale), Image.Resampling.LANCZOS)
    with tempfile.TemporaryDirectory(prefix="bc-e2e-ocr-", dir=os.environ.get("BC_TEMP_DIR")) as directory:
        png = Path(directory) / "screen.png"
        gray.save(png)
        result = subprocess.run(
            [TESSERACT, str(png), "stdout", "--psm", str(psm), "tsv"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
    if result.returncode:
        raise E2EFailure(f"tesseract exited {result.returncode}: {result.stderr.decode(errors='replace')}")
    rows = csv.DictReader(io.StringIO(result.stdout.decode(errors="replace")), delimiter="\t")
    words = []
    for row in rows:
        text = (row.get("text") or "").strip()
        if not text:
            continue
        try:
            left = int(row["left"])
            top = int(row["top"])
            width = int(row["width"])
            height = int(row["height"])
            confidence = float(row["conf"])
        except (KeyError, TypeError, ValueError):
            continue
        words.append(
            Word(
                text=text,
                confidence=confidence,
                bbox=(
                    offset_x + left / scale,
                    offset_y + top / scale,
                    offset_x + (left + width) / scale,
                    offset_y + (top + height) / scale,
                ),
            )
        )
    return words


def ocr_lines(source, region: Optional[tuple] = None, scale: int = 2, psm: int = 11, dark_binary: bool = False) -> list[TextLine]:
    words = ocr_words(source, region, scale, psm, dark_binary)
    # Re-read TSV grouping through coordinates: words on the same baseline are
    # grouped by vertical overlap, which is stable across tesseract PSMs.
    lines: list[TextLine] = []
    for word in sorted(words, key=lambda item: (item.bbox[1], item.bbox[0])):
        best = None
        best_overlap = 0.0
        for line in lines:
            left, top, right, bottom = line.bbox
            overlap = max(0.0, min(bottom, word.bbox[3]) - max(top, word.bbox[1]))
            height = max(1.0, min(bottom - top, word.bbox[3] - word.bbox[1]))
            if overlap / height > best_overlap:
                best, best_overlap = line, overlap / height
        if best is not None and best_overlap >= 0.45:
            best.words.append(word)
            best.words.sort(key=lambda item: item.bbox[0])
            best.text = " ".join(item.text for item in best.words)
            best.bbox = (
                min(best.bbox[0], word.bbox[0]),
                min(best.bbox[1], word.bbox[1]),
                max(best.bbox[2], word.bbox[2]),
                max(best.bbox[3], word.bbox[3]),
            )
        else:
            lines.append(TextLine(word.text, [word], word.bbox))
    return sorted(lines, key=lambda line: (line.bbox[1], line.bbox[0]))


def normalize(text: str) -> str:
    text = unicodedata.normalize("NFKD", text).casefold()
    return "".join(character for character in text if character.isalnum())


def _find_text_inverted(
    source,
    target: str,
    region: Optional[tuple] = None,
    scale: Optional[int] = None,
    psm: int = 11,
    fuzzy: bool = True,
    dark_binary: bool = False,
) -> TextMatch:
    """Find one unambiguous OCR target; exact matches win over fuzzy ones.

    The returned text is the full OCR line for assertions, but the centroid and
    bbox cover only the matched word/phrase. This distinction is essential when
    Expenses/Balances/Activity share one baseline.
    """
    if scale is None:
        scale = 4 if region is not None else 2
    lines = ocr_lines(source, region, scale, psm, dark_binary)
    needle = normalize(target)
    if not needle:
        raise ValueError("empty OCR target")

    def span_match(line: TextLine, score: float) -> TextMatch:
        words = line.words
        best: Optional[list[Word]] = None
        for start in range(len(words)):
            for end in range(start + 1, len(words) + 1):
                candidate = words[start:end]
                if needle in normalize(" ".join(word.text for word in candidate)):
                    if best is None or len(candidate) < len(best):
                        best = candidate
                    break
        selected = best or words
        bbox = (
            min(word.bbox[0] for word in selected),
            min(word.bbox[1] for word in selected),
            max(word.bbox[2] for word in selected),
            max(word.bbox[3] for word in selected),
        )
        centroid = Point((bbox[0] + bbox[2]) / 2, (bbox[1] + bbox[3]) / 2)
        return TextMatch(line.text, centroid, bbox, score)

    # Single-word targets are matched at word level so adjacent columns never
    # produce a centroid between two controls.
    if len(target.split()) == 1:
        words = [(line, word) for line in lines for word in line.words]
        exact_words = [(line, word) for line, word in words if normalize(word.text) == needle]
        if not exact_words:
            exact_words = [(line, word) for line, word in words if needle in normalize(word.text)]
        if len(exact_words) > 1:
            raise AmbiguousMatch(
                f"ambiguous OCR {target!r} in {region}: "
                + " | ".join(f"{word.text}@{word.centroid}" for _, word in exact_words)
            )
        if exact_words:
            line, word = exact_words[0]
            return TextMatch(line.text, word.centroid, word.bbox, 1.0)
        if fuzzy and len(needle) >= 4:
            candidates = sorted(
                ((SequenceMatcher(None, needle, normalize(word.text)).ratio(), line, word) for line, word in words),
                key=lambda item: item[0],
                reverse=True,
            )
            threshold = 0.80 if len(needle) <= 8 else 0.84
            if candidates and candidates[0][0] >= threshold:
                best_score, best_line, best_word = candidates[0]
                tied = [item for item in candidates if item[0] >= threshold and abs(item[0] - best_score) < 0.04]
                if len(tied) > 1:
                    raise AmbiguousMatch(f"ambiguous fuzzy OCR {target!r}: {[(item[2].text, item[0]) for item in tied]}")
                return TextMatch(best_line.text, best_word.centroid, best_word.bbox, best_score)
        raise NoMatch(f"OCR {target!r} not found in {region}; lines={[line.text for line in lines]}")

    exact = [line for line in lines if needle in normalize(line.text)]
    if len(exact) > 1:
        raise AmbiguousMatch(
            f"ambiguous OCR {target!r} in {region}: "
            + " | ".join(line.text for line in exact)
        )
    if exact:
        return span_match(exact[0], 1.0)
    if not fuzzy or len(needle) < 4:
        raise NoMatch(f"OCR {target!r} not found in {region}; lines={[line.text for line in lines]}")

    candidates = []
    for line in lines:
        score = SequenceMatcher(None, needle, normalize(line.text)).ratio()
        candidates.append((score, line))
    candidates.sort(key=lambda item: item[0], reverse=True)
    threshold = 0.84
    best_score, best_line = candidates[0] if candidates else (0.0, None)
    if best_line is None or best_score < threshold:
        raise NoMatch(f"OCR {target!r} not found in {region}; lines={[line.text for line in lines]}")
    tied = [line for score, line in candidates if score >= threshold and abs(score - best_score) < 0.04]
    if len(tied) > 1:
        raise AmbiguousMatch(
            f"ambiguous fuzzy OCR {target!r}: "
            + " | ".join(f"{line.text} ({score:.2f})" for score, line in candidates if line in tied)
        )
    return span_match(best_line, best_score)


def find_text(
    source,
    target: str,
    region: Optional[tuple] = None,
    scale: Optional[int] = None,
    psm: int = 11,
    fuzzy: bool = True,
) -> TextMatch:
    """Find text with inverted OCR, then a dark-ink filled-button fallback."""
    try:
        return _find_text_inverted(source, target, region, scale, psm, fuzzy, False)
    except NoMatch as inverted_error:
        try:
            return _find_text_inverted(source, target, region, scale, psm, False, True)
        except NoMatch:
            raise inverted_error


def find_positive_text(
    source,
    target: str,
    region: Optional[tuple] = None,
    psm: int = 7,
    min_area: int = 500,
) -> TextMatch:
    """OCR dark ink inside one filled positive button, excluding its border."""
    image = load_image(source)
    clusters = color_clusters(image, POSITIVE, region=region, min_area=min_area)
    if not clusters:
        raise NoMatch(f"no positive button for {target!r} in {region}")
    matches = []
    errors = []
    for cluster in clusters:
        left, top, right, bottom = cluster.bbox
        width, height = right - left, bottom - top
        interior = (
            int(left + width * 0.10),
            int(top + height * 0.20),
            int(right - width * 0.10),
            int(bottom - height * 0.20),
        )
        try:
            matches.append(_find_text_inverted(image, target, interior, 4, psm, True, True))
        except Exception as error:
            errors.append(str(error))
    if len(matches) == 1:
        return matches[0]
    if len(matches) > 1:
        raise AmbiguousMatch(f"ambiguous filled OCR {target!r}: {len(matches)} positive buttons matched")
    raise NoMatch(f"filled OCR {target!r} not found in {len(clusters)} positive clusters: {errors}")


def ocr_phrase_present(source, phrase: str, region: Optional[tuple] = None, psm: int = 11) -> bool:
    """Presence check that also works when a long header wraps across lines."""
    lines = ocr_lines(source, region, 2 if region is None else 4, psm)
    haystack = normalize(" ".join(line.text for line in lines))
    return normalize(phrase) in haystack


class Device:
    def __init__(self, shots: Path):
        self.shots = shots
        self.shots.mkdir(parents=True, exist_ok=True)

    def capture(self, name: Optional[str] = None) -> Image.Image:
        return screencap(self.shots / name if name else None)

    def tap(self, point: Point) -> None:
        adb("shell", "input", "tap", str(round(point.x)), str(round(point.y)))
        time.sleep(0.45)

    def tap_relative(self, x: float, y: float) -> None:
        image = self.capture()
        self.tap(Point(x * image.width, y * image.height))

    def tap_text(self, target: str, region: Optional[tuple] = None, psm: int = 11) -> TextMatch:
        image = self.capture()
        match = find_text(image, target, region=region, psm=psm)
        self.tap(match.centroid)
        return match

    def tap_field(self, label: str, region: Optional[tuple] = None, psm: int = 6) -> None:
        image = self.capture()
        match = find_text(image, label, region=region, psm=psm)
        # Labels sit at the top of a Slint TextField. Use the field's horizontal
        # input area, not the label centroid (which can be the EUR prefix/icon).
        self.tap(Point(image.width * 0.55, min(image.height - 1, match.bbox[3] + 45)))

    def tap_color(
        self,
        color: str,
        region: Optional[tuple] = None,
        tolerance: int = 12,
        min_area: int = 8,
        combine: bool = False,
    ) -> Cluster:
        image = self.capture()
        cluster = find_color(image, color, tolerance, region, min_area, combine)
        self.tap(cluster.centroid)
        return cluster

    def tap_positive_text(
        self,
        target: str,
        region: Optional[tuple] = None,
        psm: int = 7,
        min_area: int = 500,
    ) -> TextMatch:
        image = self.capture()
        match = find_positive_text(image, target, region, psm, min_area)
        self.tap(match.centroid)
        return match

    def input_text(self, text: str) -> None:
        adb("shell", "input", "text", text.replace(" ", "%s"))
        time.sleep(0.45)

    def key(self, code: str) -> None:
        adb("shell", "input", "keyevent", code)
        time.sleep(0.12)

    def hide_keyboard(self) -> None:
        # Back cancels the Slint editor when no IME is shown. Check the actual
        # input state instead of sending a navigation key unconditionally.
        status = adb("shell", "dumpsys", "input_method").stdout.decode(errors="replace")
        if re.search(r"\bmInputShown=true\b", status):
            self.key("KEYCODE_BACK")
            time.sleep(0.45)
        else:
            time.sleep(0.2)

    def clear_focused_field(self) -> None:
        self.key("KEYCODE_MOVE_END")
        for _ in range(24):
            self.key("KEYCODE_DEL")

    def swipe_up(self) -> None:
        image = self.capture()
        adb(
            "shell",
            "input",
            "swipe",
            str(image.width // 2),
            str(int(image.height * 0.85)),
            str(image.width // 2),
            str(int(image.height * 0.35)),
            "350",
        )
        time.sleep(0.45)


def wait_for(check: Callable[[], object], timeout: float = 5.0, interval: float = 0.4) -> object:
    deadline = time.monotonic() + timeout
    last_error: Optional[Exception] = None
    while True:
        try:
            value = check()
            if value is not None and value is not False:
                return value
        except Exception as error:  # OCR and file reads can transiently fail.
            last_error = error
        if time.monotonic() >= deadline:
            raise E2EFailure(str(last_error or "condition remained false"))
        time.sleep(interval)


def tap_text_retry(
    device: Device,
    target: str,
    check: Callable[[], object],
    region: Optional[tuple] = None,
    psm: int = 11,
) -> object:
    """Tap once, retry once only if the expected OCR/JSON does not appear."""
    errors = []
    for attempt in range(2):
        try:
            device.tap_text(target, region, psm)
        except Exception as error:
            errors.append(error)
            if attempt == 0:
                try:
                    return wait_for(check, timeout=0.8)
                except Exception as check_error:
                    errors.append(check_error)
            continue
        try:
            return wait_for(check, timeout=4.0)
        except Exception as error:
            errors.append(error)
    raise E2EFailure(f" tapping {target!r} twice did not satisfy check: {errors[-1]}")


def tap_color_retry(
    device: Device,
    color: str,
    check: Callable[[], object],
    region: Optional[tuple] = None,
    tolerance: int = 12,
    min_area: int = 8,
    combine: bool = False,
) -> object:
    errors = []
    for attempt in range(2):
        try:
            device.tap_color(color, region, tolerance, min_area, combine)
        except Exception as error:
            errors.append(error)
            if attempt == 0:
                try:
                    return wait_for(check, timeout=0.8)
                except Exception as check_error:
                    errors.append(check_error)
            continue
        try:
            return wait_for(check, timeout=4.0)
        except Exception as error:
            errors.append(error)
    raise E2EFailure(f"tapping {color} twice did not satisfy check: {errors[-1]}")


def tap_positive_text_retry(
    device: Device,
    target: str,
    check: Callable[[], object],
    region: Optional[tuple] = None,
    psm: int = 7,
    min_area: int = 500,
) -> object:
    errors = []
    for attempt in range(2):
        try:
            device.tap_positive_text(target, region, psm, min_area)
        except Exception as error:
            errors.append(error)
            continue
        try:
            return wait_for(check, timeout=4.0)
        except Exception as error:
            errors.append(error)
    raise E2EFailure(f"tapping filled {target!r} twice did not satisfy check: {errors[-1]}")


class Acceptance:
    def __init__(self, state_path: str, shots: Path):
        self.state_path = state_path
        self.device = Device(shots)
        self.shots = shots
        self.dinner_id = None
        self.dinner_row_text = "Dinner"

    def state(self) -> dict:
        result = root_adb("cat", self.state_path)
        try:
            return json.loads(result.stdout)
        except json.JSONDecodeError as error:
            raise E2EFailure(f"invalid JSON in {self.state_path}: {error}") from error

    def expenses(self, doc: dict) -> list[dict]:
        return doc["state"]["expenses"]

    def expense(self, doc: dict, description: str) -> dict:
        matches = [expense for expense in self.expenses(doc) if expense["description"] == description]
        if len(matches) != 1:
            raise E2EFailure(f"expected one expense {description!r}, got {len(matches)}")
        return matches[0]

    def ocr_check(self, target: str, region: Optional[tuple] = None, psm: int = 11) -> Callable[[], str]:
        def check() -> str:
            image = self.device.capture()
            match = find_text(image, target, region=region, psm=psm)
            return f"OCR {target!r} matched {match.text!r} at ({match.centroid.x:.0f},{match.centroid.y:.0f})"
        return check


    def positive_check(
        self,
        target: str,
        region: Optional[tuple] = None,
        psm: int = 7,
        min_area: int = 500,
    ) -> Callable[[], str]:
        def check() -> str:
            image = self.device.capture()
            match = find_positive_text(image, target, region, psm, min_area)
            return f"filled OCR {target!r} matched {match.text!r} at ({match.centroid.x:.0f},{match.centroid.y:.0f})"
        return check

    def edit_open_check(self) -> Callable[[], str]:
        """Editor-open check tolerant of tesseract word-order scrambles in the app bar."""
        def check() -> str:
            image = self.device.capture()
            words = {normalize(w.text) for w in ocr_words(image, APP_BAR, psm=11)}
            if "edit" in words and "expense" in words:
                return "OCR app bar shows Edit expense"
            raise E2EFailure(f"editor app bar not detected; words={sorted(words)[:12]}")
        return check

    def phrase_check(self, phrase: str, region: Optional[tuple] = None) -> Callable[[], str]:
        def check() -> str:
            image = self.device.capture()
            if not ocr_phrase_present(image, phrase, region):
                lines = ocr_lines(image, region)
                raise E2EFailure(f"OCR phrase {phrase!r} absent; lines={[line.text for line in lines]}")
            return f"OCR phrase {phrase!r} present"
        return check

    def state_check(self, predicate: Callable[[dict], tuple[bool, str]], description: str) -> Callable[[], str]:
        def check() -> str:
            doc = self.state()
            okay, detail = predicate(doc)
            if not okay:
                raise E2EFailure(f"{description}: {detail}")
            return f"{description}: {detail}"
        return check

    def combined(self, *checks: Callable[[], object]) -> Callable[[], str]:
        def check() -> str:
            return "; ".join(str(wait_for(lambda: check(), timeout=0.1)) for check in checks)
        return check

    def dismiss_toast(self) -> None:
        markers = ("wascreated", "wasaddedto", "grouprenamedto", "wasremovedfrom")
        image = self.device.capture()
        region = (0.02, 0.14, 0.98, 0.26)
        lines = ocr_lines(image, region, psm=11)
        toast = next((line for line in lines if any(marker in normalize(line.text) for marker in markers)), None)
        if toast is None:
            return
        self.device.tap(Point(image.width * 0.88, toast.centroid.y))

        def dismissed() -> str:
            image = self.device.capture()
            lines = ocr_lines(image, region, psm=11)
            if any(any(marker in normalize(line.text) for marker in markers) for line in lines):
                raise E2EFailure("management toast is still visible")
            return "management toast dismissed"

        wait_for(dismissed, timeout=3.0)

    def open_editor(self) -> None:
        self.dismiss_toast()
        tap_color_retry(
            self.device,
            POSITIVE,
            self.ocr_check("Amount in EUR", AMOUNT_LABEL, psm=6),
            FAB_REGION,
            min_area=500,
        )

    def enter_amount_description(self, amount: str, description: str) -> None:
        self.device.tap_field("Amount in EUR", AMOUNT_LABEL)
        self.device.input_text(amount)
        self.device.tap_field("Description", DESCRIPTION_FIELD)
        self.device.input_text(description)
        self.device.hide_keyboard()

    def save_and_wait(self, check: Callable[[], object]) -> object:
        """Save is app-bar local; never blind-retry after navigation away."""
        def positive_clusters(image: Image.Image, match: Optional[TextMatch]) -> list[Cluster]:
            if match is None:
                region = APP_BAR
            else:
                # Delete moves Save left in edit mode. Measure around the actual
                # OCR target rather than assuming the add-mode top-right slot.
                region = (
                    max(0, int(match.bbox[0] - 100)),
                    max(0, int(match.bbox[1] - 70)),
                    min(image.width, int(match.bbox[2] + 100)),
                    min(image.height, int(match.bbox[3] + 70)),
                )
            return color_clusters(image, POSITIVE, region=region, min_area=500)

        try:
            self.device.tap_text("Save", APP_BAR, psm=11)
        except Exception as lookup_error:
            # Filled green button: dark ink on positive fill is OCR-unreliable;
            # fall back to the single positive cluster in the app bar.
            image = self.device.capture()
            clusters = color_clusters(image, POSITIVE, region=APP_BAR, min_area=500)  # edit mode: Save sits left of Delete
            if len(clusters) == 1:
                self.device.tap(clusters[0].centroid)
            else:
                raise E2EFailure(f"Save lookup/tap failed: {lookup_error}; positive Save clusters in app bar right={len(clusters)}")
        try:
            return wait_for(check, timeout=5.0)
        except Exception as first_error:
            # If navigation already happened, re-check before considering a
            # second tap. This prevents duplicate creates after a slow read.
            try:
                return wait_for(check, timeout=0.8)
            except Exception:
                pass
            image = self.device.capture()
            try:
                match = find_text(image, "Save", APP_BAR, psm=11)
            except Exception:
                clusters = positive_clusters(image, None)
                raise E2EFailure(f"{first_error}; Save no longer visible; positive Save clusters={len(clusters)}")
            self.device.tap(match.centroid)
            try:
                return wait_for(check, timeout=5.0)
            except Exception as second_error:
                clusters = positive_clusters(image, match)
                raise E2EFailure(
                    f"{second_error}; Save positive clusters={len(clusters)} (expected 1 when enabled)"
                )

    def step_a(self) -> str:
        image = self.device.capture("01-home.png")
        for target in ("Trip",):
            find_text(image, target, APP_BAR_LEFT, psm=6)
        for target, region in (("Expenses", EXPENSES_TAB), ("Balances", BALANCES_TAB), ("Activity", ACTIVITY_TAB)):
            find_text(image, target, region, psm=6)
        find_text(image, "Lunch", CONTENT_BOTTOM)
        header = find_text(image, "You are owed", (0.02, 0.25, 0.98, 0.40), psm=6)
        if normalize("6.00") not in normalize(header.text):
            raise E2EFailure(f"initial header expected 6.00 EUR, got {header.text!r}")
        doc = self.state()
        if len(self.expenses(doc)) != 1:
            raise E2EFailure(f"seed expected 1 expense, got {len(self.expenses(doc))}")
        return "OCR Trip/Expenses/Balances/Activity/Lunch and 'You are owed 6.00 EUR'; JSON expenses=1"

    def step_b(self) -> str:
        self.open_editor()
        self.enter_amount_description("18", "Dinner")
        image = self.device.capture("02-editor.png")
        find_text(image, "Dinner", DESCRIPTION_FIELD, psm=6)

        def created(doc: dict) -> tuple[bool, str]:
            expenses = self.expenses(doc)
            if len(expenses) != 2:
                return False, f"expenses count expected 2, got {len(expenses)}"
            dinner = self.expense(doc, "Dinner")
            if Decimal(dinner["amount"]) != Decimal("18.00"):
                return False, f"Dinner amount expected 18.00, got {dinner['amount']!r}"
            if dinner["split_mode"] != "Equal":
                return False, f"Dinner split_mode expected Equal, got {dinner['split_mode']!r}"
            created_events = [
                event for event in doc["history"]
                if event["event_type"] == "expense.created"
                and event["payload"].get("payload", {}).get("expense", {}).get("id") == dinner["id"]
            ]
            if len(created_events) != 1:
                return False, f"Dinner expense.created events expected 1, got {len(created_events)}"
            return True, f"expenses=2, Dinner id={dinner['id']}, amount=18.00, Equal, expense.created=1"

        detail = self.save_and_wait(self.state_check(created, "create equal expense"))
        self.device.capture("03-home-after-save.png")
        header = wait_for(self.ocr_check("You are owed", (0.02, 0.25, 0.98, 0.40), psm=6))
        image = self.device.capture()
        header_match = find_text(image, "You are owed", (0.02, 0.25, 0.98, 0.40), psm=6)
        if normalize("15.00") not in normalize(header_match.text):
            raise E2EFailure(f"header after Dinner expected 15.00 EUR, got {header_match.text!r} ({header})")
        return str(detail) + "; header changed to 15.00 EUR"

    def step_c(self) -> str:
        self.open_editor()
        self.enter_amount_description("100", "Taxi")
        # Reopen the decimal/text keyboard's editor mode sheet from the chip.
        self.device.tap_text("equally", MODE_FIELD, psm=6)
        wait_for(self.ocr_check("Choose split mode", SHEET_BOTTOM, psm=6))
        tap_text_retry(
            self.device,
            "Custom",
            self.ocr_check("Ana share", psm=6),
            SHEET_BOTTOM,
            psm=6,
        )
        self.device.tap_field("Ana share")
        self.device.clear_focused_field()
        self.device.input_text("20")
        self.device.hide_keyboard()
        self.device.tap_field("Bo share")
        self.device.clear_focused_field()
        self.device.input_text("1/1")
        self.device.hide_keyboard()
        self.device.capture("04-custom.png")

        def created(doc: dict) -> tuple[bool, str]:
            if len(self.expenses(doc)) != 3:
                return False, f"expenses count expected 3, got {len(self.expenses(doc))}"
            taxi = self.expense(doc, "Taxi")
            if taxi["split_mode"] != "Custom":
                return False, f"Taxi split_mode expected Custom, got {taxi['split_mode']!r}"
            splits = {split["entity_id"]: split["kind"] for split in taxi["splits"]}
            ana = splits.get(ANA, {})
            bo = splits.get(BO, {})
            if set(ana) != {"Fixed"} or float(ana["Fixed"]) != 20:
                return False, f"Ana split expected Fixed 20, got {ana}"
            ratio = bo.get("Ratio", {})
            if ratio.get("numerator") != "1" or ratio.get("denominator") != "1":
                return False, f"Bo split expected Ratio 1/1, got {bo}"
            return True, f"Taxi Custom splits Ana=Fixed 20 Bo=Ratio 1/1 id={taxi['id']}"

        return str(self.save_and_wait(self.state_check(created, "create custom split")))

    def step_d(self) -> str:
        # Note: synthetic KEYCODE_DEL is not delivered to the Slint native view
        # on this emulator, so fields can't be cleared — edit by appending.
        before = self.state()
        dinner = self.expense(before, "Dinner")
        dinner_id = dinner["id"]
        old_desc = dinner["description"]
        self.dinner_id = dinner_id
        tap_text_retry(
            self.device,
            "Dinner",
            self.edit_open_check(),
            CONTENT_BOTTOM,
        )
        # Synthetic DEL is not delivered to the Slint view on this emulator, so
        # fields can't be cleared — edit by appending: amount 18 -> 185, and a
        # digit into the description (cursor position varies; assert "changed").
        self.device.tap_field("Amount in EUR", AMOUNT_LABEL)
        self.device.input_text("5")
        self.device.tap_field("Description", DESCRIPTION_FIELD)
        self.device.input_text("2")
        self.device.hide_keyboard()
        self.device.capture("05-edit.png")
        self.dinner_row_text = "185.00"  # row shows the edited total

        def updated(doc: dict) -> tuple[bool, str]:
            if len(self.expenses(doc)) != 3:
                return False, f"edit changed expense count: expected 3, got {len(self.expenses(doc))}"
            edited = next((e for e in self.expenses(doc) if e["id"] == dinner_id), None)
            if edited is None:
                return False, f"expense {dinner_id} missing after edit"
            if Decimal(edited["amount"]) != Decimal("185.00"):
                return False, f"amount expected 185.00 after append, got {edited['amount']!r}"
            if edited["description"] == old_desc:
                return False, f"description unchanged after edit: {edited['description']!r}"
            updates = [
                event for event in doc["history"]
                if event["event_type"] == "expense.updated"
                and event["payload"].get("payload", {}).get("expense_id") == dinner_id
            ]
            if not updates:
                return False, f"no expense.updated history for {dinner_id}"
            return True, f"same id={dinner_id}, desc {old_desc!r}->{edited['description']!r}, amount=185.00, expense.updated={len(updates)}"

        return str(self.save_and_wait(self.state_check(updated, "edit equal expense")))

    def step_e(self) -> str:
        dinner_id = self.dinner_id
        tap_text_retry(
            self.device,
            self.dinner_row_text,
            self.edit_open_check(),
            CONTENT_BOTTOM,
        )

        def deleted(doc: dict) -> tuple[bool, str]:
            if any(expense["id"] == dinner_id for expense in self.expenses(doc)):
                return False, f"Dinner {dinner_id} still present"
            if len(self.expenses(doc)) != 2:
                return False, f"expenses count expected 2 after delete, got {len(self.expenses(doc))}"
            events = [
                event for event in doc["history"]
                if event["event_type"] == "expense.deleted"
                and event["payload"].get("payload", {}).get("expense_id") == dinner_id
            ]
            if not events:
                return False, f"no expense.deleted history for {dinner_id}"
            return True, f"Dinner removed; expenses=2; expense.deleted={len(events)}"

        # "Delete expense" is negative-colored text; OCR is unreliable on it,
        # so tap the negative-color cluster in the app bar.
        detail = tap_color_retry(
            self.device,
            NEGATIVE,
            self.state_check(deleted, "delete expense"),
            APP_BAR,
            min_area=500,
            combine=True,
        )
        self.device.capture("06-delete.png")
        return str(detail)

    def step_f(self) -> str:
        def signed_balance() -> str:
            image = self.device.capture()
            lines = ocr_lines(image, CONTENT_BOTTOM, scale=2, psm=11)
            for line in lines:
                if re.search(r"[+-]\s*\d+(?:\.\d{2})?", line.text):
                    return f"signed balance OCR {line.text!r}"
            raise E2EFailure(f"no signed amount in Balances OCR: {[line.text for line in lines]}")

        balance_detail = tap_text_retry(self.device, "Balances", signed_balance, BALANCES_TAB, psm=6)
        self.device.capture("07-balances.png")

        def activity_row() -> str:
            image = self.device.capture()
            match = find_text(image, "Taxi", CONTENT_BOTTOM)
            if "added" not in normalize(match.text):
                raise E2EFailure(f"Taxi activity row does not contain 'added': {match.text!r}")
            return f"activity OCR {match.text!r}"

        activity_detail = tap_text_retry(self.device, "Activity", activity_row, ACTIVITY_TAB, psm=6)
        self.device.capture("08-activity.png")
        return f"{balance_detail}; {activity_detail}"

    def step_g(self) -> str:
        trip_expense_ids = {expense["id"] for expense in self.expenses(self.state()) if expense["ledger_id"] == TRIP}

        def other_selected(doc: dict) -> tuple[bool, str]:
            current = doc["state"]["session"]["current_ledger"]
            if current != OTHER:
                return False, f"current_ledger expected {OTHER}, got {current}"
            remaining_trip = {expense["id"] for expense in self.expenses(doc) if expense["ledger_id"] == TRIP}
            if remaining_trip != trip_expense_ids:
                return False, f"Trip expenses changed on switch: expected {trip_expense_ids}, got {remaining_trip}"
            return True, f"current_ledger=Other; all {len(trip_expense_ids)} Trip expenses retained in JSON"

        tap_text_retry(
            self.device,
            "Trip",
            self.ocr_check("Groups", SHEET_TITLE, psm=6),
            APP_BAR_TITLE,
            psm=11,
        )
        tap_text_retry(
            self.device,
            "Other",
            self.combined(
                self.ocr_check("Other", APP_BAR_TITLE, psm=11),
                self.state_check(other_selected, "ledger switch to Other"),
            ),
            SHEET_BOTTOM,
            psm=6,
        )
        self.device.capture("09-ledger-other.png")

        def trip_selected(doc: dict) -> tuple[bool, str]:
            current = doc["state"]["session"]["current_ledger"]
            if current != TRIP:
                return False, f"current_ledger expected {TRIP}, got {current}"
            remaining_trip = {expense["id"] for expense in self.expenses(doc) if expense["ledger_id"] == TRIP}
            if remaining_trip != trip_expense_ids:
                return False, f"Trip expenses changed after return: expected {trip_expense_ids}, got {remaining_trip}"
            return True, f"current_ledger=Trip; both ledgers and all {len(trip_expense_ids)} Trip expenses intact"

        tap_text_retry(
            self.device,
            "Other",
            self.ocr_check("Groups", SHEET_TITLE, psm=6),
            APP_BAR_TITLE,
            psm=11,
        )
        tap_text_retry(
            self.device,
            "Trip",
            self.combined(
                self.ocr_check("Trip", APP_BAR_TITLE, psm=11),
                self.state_check(trip_selected, "ledger switch back to Trip"),
            ),
            SHEET_BOTTOM,
            psm=6,
        )
        self.device.capture("10-ledger-trip.png")
        return f"Other then Trip selected; {len(trip_expense_ids)} Trip expenses survived both switches"

    def inject_review(self) -> None:
        tap_color_retry(
            self.device,
            WARNING_INK,
            self.ocr_check("Conflict review", APP_BAR_LEFT, psm=6),
            WARN_REGION,
            tolerance=20,
            min_area=2,
            combine=True,
        )

    def step_h(self) -> str:
        self.inject_review()
        image = self.device.capture("11-review.png")
        find_text(image, "Conflict review", APP_BAR_LEFT, psm=6)
        find_text(image, "Keep this version", REVIEW_ACTIONS, psm=6)
        find_text(image, "Delete expense", REVIEW_ACTIONS, psm=6)
        choice_lines = [line for line in ocr_lines(image) if "lunch" in normalize(line.text)]
        if not choice_lines:
            raise E2EFailure("no Lunch choice row OCR in Conflict review")

        # Inject opens Review directly. Go back once to inspect the still-open
        # dispute's Home header, then reopen through the header action.
        tap_color_retry(
            self.device,
            CARD,
            self.phrase_check("Balances are hidden while a conflict is open"),
            BACK_REGION,
            min_area=100,
        )
        self.device.capture("10b-dispute-hidden.png")
        tap_text_retry(
            self.device,
            "Review conflict",
            self.ocr_check("Conflict review", APP_BAR_LEFT, psm=6),
            REVIEW_CONFLICT_BUTTON,
            psm=7,
        )
        def keep_enabled() -> str:
            image = self.device.capture()
            clusters = color_clusters(image, POSITIVE, region=REVIEW_ACTIONS, min_area=500)
            if len(clusters) != 1:
                raise E2EFailure(f"Keep enabled expected one positive action cluster, got {len(clusters)}")
            return f"Keep enabled positive cluster area={clusters[0].area}"

        tap_text_retry(
            self.device,
            "conflicting",
            keep_enabled,
            psm=11,
        )
        lunch_id = SEEDED_EXPENSE

        def kept(doc: dict) -> tuple[bool, str]:
            lunch = next((expense for expense in self.expenses(doc) if expense["id"] == lunch_id), None)
            if lunch is None:
                return False, "seeded Lunch missing after Keep"
            if "conflicting edit" not in lunch["description"]:
                return False, f"Keep did not apply picked version: {lunch['description']!r}"
            updates = [
                event for event in doc["history"]
                if event["event_type"] == "expense.resolved"
                and event["payload"].get("payload", {}).get("expense_id") == lunch_id
            ]
            if not updates:
                return False, "Keep emitted no expense.resolved"
            return True, f"Keep applied {lunch['description']!r}; expense.resolved={len(updates)}"

        keep_detail = tap_text_retry(
            self.device,
            "Keep this version",
            self.state_check(kept, "resolve dispute with Keep"),
            REVIEW_ACTIONS,
            psm=6,
        )
        self.device.capture("12-keep.png")
        wait_for(self.ocr_check("You are owed", (0.02, 0.25, 0.98, 0.40), psm=6))

        self.inject_review()
        lunch_before_delete = self.state()

        def dispute_deleted(doc: dict) -> tuple[bool, str]:
            if any(expense["id"] == lunch_id for expense in self.expenses(doc)):
                return False, "Lunch still present after dispute Delete"
            events = [
                event for event in doc["history"]
                if event["event_type"] == "expense.resolved"
                and event["payload"].get("payload", {}).get("expense_id") == lunch_id
            ]
            if not events:
                return False, "dispute Delete emitted no expense.resolved"
            return True, f"Lunch deleted by dispute; expense.resolved={len(events)}; expenses={len(self.expenses(doc))}"

        delete_detail = tap_text_retry(
            self.device,
            "Delete expense",
            self.state_check(dispute_deleted, "resolve dispute with Delete"),
            REVIEW_ACTIONS,
            psm=6,
        )
        self.device.capture("13-delete.png")
        if self.state() == lunch_before_delete:
            raise E2EFailure("state document unchanged after dispute Delete")
        return f"{keep_detail}; {delete_detail}"

    def step_i(self) -> str:
        before = self.state()
        adb("shell", "am", "force-stop", PACKAGE)
        time.sleep(0.5)
        adb("shell", "am", "start", "-W", "-n", f"{PACKAGE}/{ACTIVITY}")
        time.sleep(2.0)
        focus = adb("shell", "dumpsys", "window").stdout.decode(errors="replace")
        if "mCurrentFocus" not in focus or PACKAGE not in focus:
            raise E2EFailure("app is not foreground after restart")
        self.device.capture("14-restart.png")
        wait_for(self.ocr_check("Trip", APP_BAR_LEFT, psm=6))
        wait_for(self.ocr_check("Taxi", CONTENT_BOTTOM))
        after = self.state()
        if after != before:
            raise E2EFailure("state.json changed across force-stop/relaunch without pm clear")
        return f"restart preserved equivalent JSON data; Trip/Taxi visible; expenses={len(self.expenses(after))}"

    def entity(self, doc: dict, name: str) -> dict:
        matches = [entity for entity in doc["state"]["entities"] if entity["display_name"] == name]
        if len(matches) != 1:
            raise E2EFailure(f"expected one entity {name!r}, got {len(matches)}")
        return matches[0]

    def entity_by_id(self, doc: dict, entity_id: str) -> dict:
        matches = [entity for entity in doc["state"]["entities"] if entity["id"] == entity_id]
        if len(matches) != 1:
            raise E2EFailure(f"expected one entity id {entity_id}, got {len(matches)}")
        return matches[0]

    def ledger(self, doc: dict, name: str) -> dict:
        matches = [ledger for ledger in doc["state"]["ledgers"] if ledger["display_name"] == name]
        if len(matches) != 1:
            raise E2EFailure(f"expected one ledger {name!r}, got {len(matches)}")
        return matches[0]

    def change_check(
        self,
        before: dict,
        event_types: list[str],
        predicate: Callable[[dict], tuple[bool, str]],
        description: str,
    ) -> Callable[[], str]:
        """Require one version/CommittedChange delta and an exact event batch."""
        def check() -> str:
            after = self.state()
            if after["version"] != before["version"] + 1:
                raise E2EFailure(
                    f"{description}: expected one version bump {before['version']} -> {before['version'] + 1}, "
                    f"got {after['version']}"
                )
            if after["state"].get("version") != after["version"]:
                raise E2EFailure(f"{description}: state/document versions differ")
            before_changes = before["changes"]
            after_changes = after["changes"]
            if len(after_changes) != len(before_changes) + 1 or after_changes[:-1] != before_changes:
                raise E2EFailure(
                    f"{description}: expected exactly one appended CommittedChange, "
                    f"got {len(before_changes)} -> {len(after_changes)}"
                )
            before_history = before["history"]
            after_history = after["history"]
            if after_history[: len(before_history)] != before_history:
                raise E2EFailure(f"{description}: existing history changed")
            appended = after_history[len(before_history) :]
            actual_types = [event["event_type"] for event in appended]
            if actual_types != event_types:
                raise E2EFailure(
                    f"{description}: expected atomic events {event_types}, got {actual_types}"
                )
            okay, detail = predicate(after)
            if not okay:
                raise E2EFailure(f"{description}: {detail}")
            change_id = after_changes[-1]["change_id"]
            return (
                f"{description}: one CommittedChange {change_id} / version {after['version']} "
                f"with {len(appended)} event(s) {actual_types}; {detail}"
            )
        return check

    def reset_management_seed(self) -> dict:
        adb("shell", "am", "force-stop", PACKAGE)
        time.sleep(0.5)
        model = {
            "version": 0,
            "entities": [{"id": ANA, "display_name": "Ana", "removed": False}],
            "ledgers": [],
            "expenses": [],
            "settlements": [],
            "last_event": {},
            "session": {
                "screen": "Groups",
                "selected_entity": ANA,
                "current_ledger": None,
                "editing_expense": None,
                "draft": {
                    "description": "",
                    "amount_text": "",
                    "currency": "EUR",
                    "datetime_text": "",
                    "paid_by": None,
                    "split_mode": "Equal",
                    "split_among": [],
                    "custom": [],
                    "error": None,
                },
                "settle": {"from": None, "to": None, "amount_text": "", "error": None},
            },
        }
        document = {
            "format_version": 1,
            "version": 0,
            "changes": [],
            "history": [],
            "state": model,
        }
        payload = json.dumps(document).encode()
        adb(
            "shell",
            f"su 0 sh -c 'cat > {self.state_path} && chmod 666 {self.state_path}'",
            stdin=payload,
        )
        adb("shell", "am", "start", "-W", "-n", f"{PACKAGE}/{ACTIVITY}")
        time.sleep(2.0)
        wait_for(
            self.combined(
                self.phrase_check("No groups yet."),
                self.positive_check("New group", EMPTY_GROUP_CTA),
            ),
            timeout=8.0,
        )
        self.device.capture("14b-management-empty.png")
        return document

    def open_group_settings(self) -> None:
        tap_text_retry(
            self.device,
            "Ana",
            self.ocr_check("Group settings", APP_BAR_TITLE, psm=11),
            HOME_MEMBERS,
            psm=11,
        )

    def go_home(self, title: str) -> None:
        self.dismiss_toast()
        tap_color_retry(
            self.device,
            CARD,
            self.ocr_check(title, APP_BAR_TITLE, psm=11),
            SETTINGS_BACK,
            min_area=100,
        )

    def tap_inline_submit(
        self,
        target: str,
        check: Callable[[], object],
        cancel_region: Optional[tuple] = CONTENT_BOTTOM,
    ) -> object:
        """Tap the filled submit button beside Cancel, never the sheet title."""
        errors = []
        for attempt in range(2):
            try:
                image = self.device.capture()
                cancel = find_text(image, "Cancel", cancel_region, psm=11)
                region = (
                    int(image.width * 0.45),
                    max(0, int(cancel.bbox[1] - 60)),
                    int(image.width * 0.99),
                    min(image.height, int(cancel.bbox[3] + 60)),
                )
                try:
                    match = find_text(image, target, region, psm=11)
                    point = match.centroid
                except Exception:
                    clusters = color_clusters(image, POSITIVE, region=region, min_area=500)
                    if len(clusters) != 1:
                        raise E2EFailure(f"expected one filled {target} cluster beside Cancel, got {len(clusters)}")
                    point = clusters[0].centroid
                self.device.tap(point)
            except Exception as error:
                errors.append(error)
                continue
            try:
                return wait_for(check, timeout=5.0)
            except Exception as error:
                errors.append(error)
                try:
                    return wait_for(check, timeout=0.8)
                except Exception:
                    pass
                try:
                    find_text(self.device.capture(), "Cancel", cancel_region, psm=11)
                except Exception:
                    raise E2EFailure(f"{target} submitted but check failed: {errors[-1]}")
        raise E2EFailure(f"tapping inline {target!r} did not satisfy check: {errors[-1]}")

    def assert_self_chip_locked(self) -> str:
        """The disabled check left of Ana proves selected; a tap must not clear it."""
        def inspect() -> tuple[TextMatch, int]:
            image = self.device.capture()
            match = find_text(image, "Ana", SELF_CHIP, psm=11)
            check_region = (
                max(0, int(match.bbox[0] - 65)),
                max(0, int(match.bbox[1] - 12)),
                max(0, int(match.bbox[0] - 5)),
                int(match.bbox[3] + 12),
            )
            clusters = color_clusters(image, DISABLED_INK, region=check_region, tolerance=8, min_area=20)
            if not clusters:
                raise E2EFailure("Ana self chip has no disabled check mark; it is not visibly preselected+locked")
            return match, sum(cluster.area for cluster in clusters)

        match, before_area = inspect()
        self.device.tap(match.centroid)
        _, after_area = inspect()
        return f"Ana (you) disabled check present before/after tap (ink area {before_area}/{after_area}); locked and preselected"

    def stage_new_group_person(self, name: str, unchanged: dict) -> None:
        tap_text_retry(
            self.device,
            "New member",
            self.phrase_check("Save or cancel the open name editor"),
            psm=11,
        )
        self.device.hide_keyboard()
        image = self.device.capture()
        cancel = find_text(image, "Cancel", CONTENT_BOTTOM, psm=11)
        field_region = (
            0.02,
            max(0.0, (cancel.bbox[1] - 360) / image.height),
            0.98,
            max(0.01, (cancel.bbox[1] - 30) / image.height),
        )
        self.device.tap_field("Name", field_region, psm=6)
        self.device.input_text(name)
        self.device.hide_keyboard()

        def staged() -> str:
            if self.state() != unchanged:
                raise E2EFailure(f"staging {name} persisted data before Create group")
            image = self.device.capture()
            match = find_positive_text(image, name, GROUP_FORM, psm=7, min_area=100)
            return f"staged chip {name!r} at ({match.centroid.x:.0f},{match.centroid.y:.0f}); JSON unchanged"

        detail = self.tap_inline_submit("Add member", staged)
        print(f"    {detail}", flush=True)

    def create_group(self, check: Callable[[], object]) -> object:
        errors = []
        for attempt in range(3):
            image = self.device.capture()
            try:
                try:
                    match = find_positive_text(image, "Create group", APP_BAR, psm=7)
                except Exception:
                    match = find_positive_text(image, "Create group", psm=7)
                self.device.tap(match.centroid)
            except Exception as error:
                errors.append(error)
                self.device.swipe_up()
                continue
            try:
                return wait_for(check, timeout=5.0)
            except Exception as error:
                errors.append(error)
                try:
                    return wait_for(check, timeout=0.8)
                except Exception:
                    pass
                try:
                    find_positive_text(self.device.capture(), "Create group", psm=7)
                except Exception:
                    raise E2EFailure(f"Create group submitted but check failed: {errors[-1]}")
        raise E2EFailure(f"Create group was not found/tapped successfully: {errors[-1]}")

    def step_j(self) -> str:
        seed = self.reset_management_seed()
        tap_color_retry(
            self.device,
            POSITIVE,
            self.ocr_check("Group name", GROUP_NAME_FIELD, psm=6),
            EMPTY_GROUP_CTA,
            min_area=500,
        )
        self.device.tap_field("Group name", GROUP_NAME_FIELD, psm=6)
        self.device.input_text("Lisbon")
        self.device.hide_keyboard()
        self_chip_detail = self.assert_self_chip_locked()
        print(f"    {self_chip_detail}", flush=True)
        self.stage_new_group_person("Bo", seed)
        self.stage_new_group_person("Cy", seed)
        if self.state() != seed:
            raise E2EFailure("new-group draft changed persisted state before Create group")
        image = self.device.capture("15-new-group.png")
        find_text(image, "Lisbon", GROUP_NAME_FIELD, psm=6)
        find_positive_text(image, "Bo", GROUP_FORM, psm=7, min_area=100)
        find_positive_text(image, "Cy", GROUP_FORM, psm=7, min_area=100)

        def created(doc: dict) -> tuple[bool, str]:
            if len(doc["state"]["ledgers"]) != 1 or len(doc["state"]["expenses"]) != 0:
                return False, "expected ONE expense-free group"
            ledger = self.ledger(doc, "Lisbon")
            names = [entity["display_name"] for entity in doc["state"]["entities"]]
            if names != ["Ana", "Bo", "Cy"]:
                return False, f"entities expected [Ana, Bo, Cy], got {names}"
            if any(entity["removed"] for entity in doc["state"]["entities"]):
                return False, "new entities must not be tombstoned"
            participants = [
                self.entity_by_id(doc, entity_id)["display_name"]
                for entity_id in ledger["participants"]
            ]
            if participants != ["Ana", "Bo", "Cy"]:
                return False, f"participants expected [Ana, Bo, Cy], got {participants}"
            if doc["state"]["session"]["current_ledger"] != ledger["id"]:
                return False, "Lisbon is not the current ledger"
            added = [
                event["payload"]["payload"]["entity"]["display_name"]
                for event in doc["history"]
                if event["event_type"] == "entity.added"
            ]
            if added != ["Bo", "Cy"]:
                return False, f"entity.added payload names expected [Bo, Cy], got {added}"
            self.lisbon_id = ledger["id"]
            self.bo_id = self.entity(doc, "Bo")["id"]
            self.cy_id = self.entity(doc, "Cy")["id"]
            return True, f"ledger={ledger['id']}, participants={participants}, entities={names}, expenses=0"

        detail = self.create_group(self.change_check(seed, ["entity.added", "entity.added", "ledger.created"], created, "create Lisbon atomically"))
        wait_for(self.ocr_check("Lisbon", APP_BAR_TITLE, psm=11), timeout=5.0)
        self.device.capture("16-home-lisbon.png")
        return str(detail) + "; Home title Lisbon; " + self_chip_detail

    def step_k(self) -> str:
        before = self.state()
        self.open_editor()
        self.enter_amount_description("12", "Lunch")
        # Keep Bo unused for the removal flow in step n; equal split is Ana only.
        self.device.tap_positive_text("Bo", EQUAL_CHIPS, psm=7, min_area=100)
        self.device.tap_positive_text("Cy", EQUAL_CHIPS, psm=7, min_area=100)

        def created(doc: dict) -> tuple[bool, str]:
            if len(self.expenses(doc)) != 1:
                return False, f"expected one expense, got {len(self.expenses(doc))}"
            lunch = self.expense(doc, "Lunch")
            if lunch["ledger_id"] != self.lisbon_id:
                return False, "Lunch landed in the wrong ledger"
            if Decimal(lunch["amount"]) != Decimal("12.00") or lunch["split_mode"] != "Equal":
                return False, f"Lunch amount/mode mismatch: {lunch['amount']} {lunch['split_mode']}"
            split_names = [self.entity_by_id(doc, split["entity_id"])["display_name"] for split in lunch["splits"]]
            if split_names != ["Ana"]:
                return False, f"Lunch equal splits expected [Ana], got {split_names}"
            self.lunch_id = lunch["id"]
            return True, f"Lunch id={lunch['id']}, amount=12.00, Equal splits={split_names}"

        return str(self.save_and_wait(self.change_check(before, ["expense.created"], created, "create Lunch in Lisbon")))

    def step_l(self) -> str:
        self.dismiss_toast()
        self.open_group_settings()
        before = self.state()
        tap_text_retry(
            self.device,
            "Add member",
            self.phrase_check("Everyone is already in this group.", ADD_MEMBER_SHEET),
            SETTINGS_CONTENT,
            psm=11,
        )
        image = self.device.capture()
        if not ocr_phrase_present(image, "Everyone is already in this group.", ADD_MEMBER_SHEET):
            raise E2EFailure("add-member sheet does not show the all-included empty state")
        ledger = self.ledger(before, "Lisbon")
        if set(ledger["participants"]) != {entity["id"] for entity in before["state"]["entities"]}:
            raise E2EFailure("add-member empty state precondition failed: not every entity is a participant")

        tap_text_retry(
            self.device,
            "New member",
            self.ocr_check("Name", ADD_MEMBER_SHEET, psm=6),
            ADD_MEMBER_SHEET,
            psm=11,
        )
        self.device.hide_keyboard()
        image = self.device.capture()
        cancel = find_text(image, "Cancel", ADD_MEMBER_SHEET, psm=11)
        field_region = (
            0.02,
            max(0.24, (cancel.bbox[1] - 550) / image.height),
            0.98,
            max(0.25, (cancel.bbox[1] - 30) / image.height),
        )
        self.device.tap_field("Name", field_region, psm=6)
        self.device.input_text("Dee")
        self.device.hide_keyboard()

        def added(doc: dict) -> tuple[bool, str]:
            dee = self.entity(doc, "Dee")
            if dee["removed"]:
                return False, "Dee must be active, not tombstoned"
            ledger = self.ledger(doc, "Lisbon")
            participants = [self.entity_by_id(doc, entity_id)["display_name"] for entity_id in ledger["participants"]]
            if participants != ["Ana", "Bo", "Cy", "Dee"]:
                return False, f"participants expected [Ana, Bo, Cy, Dee], got {participants}"
            entity_events = [event for event in doc["history"] if event["event_type"] == "entity.added" and event["payload"]["payload"]["entity"]["id"] == dee["id"]]
            member_events = [event for event in doc["history"] if event["event_type"] == "ledger.participant_added" and event["payload"]["payload"].get("entity_id") == dee["id"]]
            if len(entity_events) != 1 or len(member_events) != 1:
                return False, "Dee entity.added and ledger.participant_added payloads must each occur once"
            self.dee_id = dee["id"]
            return True, f"Dee id={dee['id']}, participants={participants}, entity+membership payloads correlated"

        detail = self.tap_inline_submit(
            "Add member",
            self.change_check(before, ["entity.added", "ledger.participant_added"], added, "add Dee atomically"),
            ADD_MEMBER_SHEET,
        )
        self.dismiss_toast()
        wait_for(self.ocr_check("Dee", SETTINGS_MEMBERS, psm=11), timeout=5.0)
        self.device.capture("17-add-member.png")
        return str(detail) + "; settings shows Dee"

    def step_m(self) -> str:
        before = self.state()
        tap_text_retry(
            self.device,
            "Rename",
            self.ocr_check("Cancel", SETTINGS_CONTENT, psm=11),
            SETTINGS_RENAME,
            psm=11,
        )
        # Wait for Slint's initial selection, then hide the IME to collapse it
        # at the end while retaining focus. Separate IME events append cleanly.
        def selection_visible() -> int:
            image = self.device.capture()
            return find_color(image, SELECTION_INK, region=RENAME_FIELD, min_area=500).area

        wait_for(selection_visible, timeout=4.0)
        self.device.hide_keyboard()

        def selection_collapsed() -> bool:
            image = self.device.capture()
            clusters = color_clusters(image, SELECTION_INK, region=RENAME_FIELD, min_area=500)
            if clusters:
                raise E2EFailure("rename selection did not collapse after hiding the IME")
            return True

        wait_for(selection_collapsed, timeout=3.0)
        for character in " 2026":
            self.device.input_text(character)
        self.device.hide_keyboard()
        image = self.device.capture()
        field_lines = ocr_lines(image, RENAME_FIELD, psm=11)
        field_text = " ".join(line.text for line in field_lines)
        if not re.search(r"Lisbon\D+2026", field_text, re.IGNORECASE):
            raise E2EFailure(f"rename field is not exactly 'Lisbon 2026' before Save; OCR={field_text!r}")

        def renamed(doc: dict) -> tuple[bool, str]:
            ledger = self.ledger(doc, "Lisbon 2026")
            if ledger["id"] != self.lisbon_id:
                return False, "rename replaced the ledger identity instead of updating it"
            events = [
                event for event in doc["history"]
                if event["event_type"] == "ledger.renamed"
                and event["payload"]["payload"].get("ledger_id") == self.lisbon_id
                and event["payload"]["payload"].get("new_display_name") == "Lisbon 2026"
            ]
            if len(events) != 1:
                return False, f"expected one correlated ledger.renamed, got {len(events)}"
            return True, f"ledger {self.lisbon_id} display_name=Lisbon 2026"

        detail = self.tap_inline_submit(
            "Save",
            self.change_check(before, ["ledger.renamed"], renamed, "rename Lisbon"),
            SETTINGS_CONTENT,
        )
        wait_for(self.ocr_check("Lisbon 2026", SETTINGS_CONTENT, psm=11), timeout=5.0)
        self.go_home("Lisbon 2026")
        self.device.capture("18-rename.png")
        return str(detail) + "; settings and Home title show Lisbon 2026"

    def step_n(self) -> str:
        before_expense = self.state()
        self.open_editor()
        self.enter_amount_description("7", "Cy coffee")
        # Default equal selection includes everyone; leave only Ana and Cy so
        # Bo remains unused and can be removed later in this step.
        self.device.tap_positive_text("Bo", EQUAL_CHIPS, psm=7, min_area=100)
        self.device.tap_positive_text("Dee", EQUAL_CHIPS, psm=7, min_area=100)

        def expense_created(doc: dict) -> tuple[bool, str]:
            expense = self.expense(doc, "Cy coffee")
            split_names = [self.entity_by_id(doc, split["entity_id"])["display_name"] for split in expense["splits"]]
            if expense["ledger_id"] != self.lisbon_id or split_names != ["Ana", "Cy"]:
                return False, f"Cy coffee ledger/splits mismatch: {expense['ledger_id']} {split_names}"
            if Decimal(expense["amount"]) != Decimal("7.00") or expense["split_mode"] != "Equal":
                return False, "Cy coffee amount/mode mismatch"
            self.cy_expense_id = expense["id"]
            return True, f"Cy coffee id={expense['id']}, Equal splits={split_names}"

        expense_detail = self.save_and_wait(
            self.change_check(before_expense, ["expense.created"], expense_created, "create Cy expense")
        )
        self.open_group_settings()
        tap_text_retry(
            self.device,
            "Cy",
            self.phrase_check("Cy is included in an expense in this group.", SHEET_FULL),
            SETTINGS_MEMBERS,
            psm=11,
        )
        image = self.device.capture("19-remove-blocked.png")
        find_text(image, "Remove from group", SHEET_FULL, psm=11)
        negative = color_clusters(image, NEGATIVE, region=SHEET_BOTTOM, min_area=20)
        if negative:
            raise E2EFailure(f"Cy Remove appears enabled: {len(negative)} negative clusters")
        blocked_detail = "Cy typed expense-reference reason visible; Remove from group has no enabled negative ink"

        self.device.tap_text("Close", SHEET_BOTTOM, psm=11)
        tap_text_retry(
            self.device,
            "Bo",
            self.phrase_check("This removes Bo from Lisbon 2026 only.", SHEET_FULL),
            SETTINGS_MEMBERS,
            psm=11,
        )
        image = self.device.capture()
        if not color_clusters(image, NEGATIVE, region=SHEET_BOTTOM, min_area=20):
            raise E2EFailure("Bo Remove is not enabled (no negative button ink)")
        before_remove = self.state()
        for expense in self.expenses(before_remove):
            if expense["ledger_id"] != self.lisbon_id:
                continue
            referenced = expense["paid_by"] == self.bo_id or any(split["entity_id"] == self.bo_id for split in expense["splits"])
            if referenced:
                raise E2EFailure(f"Bo removal precondition failed: Bo is referenced by {expense['description']!r}")

        def removed(doc: dict) -> tuple[bool, str]:
            ledger = self.ledger(doc, "Lisbon 2026")
            participants = [self.entity_by_id(doc, entity_id)["display_name"] for entity_id in ledger["participants"]]
            if participants != ["Ana", "Cy", "Dee"]:
                return False, f"participants after Bo removal expected [Ana, Cy, Dee], got {participants}"
            bo = self.entity(doc, "Bo")
            if bo["id"] != self.bo_id or bo["removed"]:
                return False, "Bo entity must still exist and remain active (not tombstoned)"
            events = [
                event for event in doc["history"]
                if event["event_type"] == "ledger.participant_removed"
                and event["payload"]["payload"].get("entity_id") == self.bo_id
                and event["payload"]["payload"].get("ledger_id") == self.lisbon_id
            ]
            if len(events) != 1:
                return False, f"expected one correlated participant_removed, got {len(events)}"
            if any(event["event_type"] == "entity.removed" for event in doc["history"]):
                return False, "group-only removal incorrectly emitted entity.removed"
            return True, f"Bo participant removed; entity {self.bo_id} active; participants={participants}"

        remove_detail = tap_color_retry(
            self.device,
            NEGATIVE,
            self.change_check(before_remove, ["ledger.participant_removed"], removed, "remove unused Bo"),
            SHEET_BOTTOM,
            min_area=20,
            combine=True,
        )
        self.dismiss_toast()
        tap_text_retry(
            self.device,
            "Add member",
            self.ocr_check("Bo", ADD_MEMBER_SHEET, psm=11),
            SETTINGS_CONTENT,
            psm=11,
        )
        image = self.device.capture("20-remove-bo.png")
        find_text(image, "Bo", ADD_MEMBER_SHEET, psm=11)
        return f"{expense_detail}; {blocked_detail}; {remove_detail}; Bo is available in add-member sheet"

    def step_o(self) -> str:
        self.device.tap_text("Close", ADD_MEMBER_SHEET, psm=11)
        self.go_home("Lisbon 2026")
        before = self.state()
        lisbon_expense_ids = {
            expense["id"] for expense in self.expenses(before) if expense["ledger_id"] == self.lisbon_id
        }
        if len(lisbon_expense_ids) != 2:
            raise E2EFailure(f"second-group precondition expected two Lisbon expenses, got {len(lisbon_expense_ids)}")
        entity_ids = {entity["id"] for entity in before["state"]["entities"]}

        tap_text_retry(
            self.device,
            "Lisbon 2026",
            self.ocr_check("Groups", SHEET_TITLE, psm=6),
            APP_BAR_TITLE,
            psm=11,
        )
        tap_positive_text_retry(
            self.device,
            "New group",
            self.ocr_check("Group name", GROUP_NAME_FIELD, psm=6),
            SHEET_BOTTOM,
        )
        self.device.tap_field("Group name", GROUP_NAME_FIELD, psm=6)
        self.device.input_text("Weekend")
        self.device.hide_keyboard()
        before_create = self.state()

        def created(doc: dict) -> tuple[bool, str]:
            if len(doc["state"]["ledgers"]) != 2:
                return False, f"expected two ledgers, got {len(doc['state']['ledgers'])}"
            weekend = self.ledger(doc, "Weekend")
            participants = [self.entity_by_id(doc, entity_id)["display_name"] for entity_id in weekend["participants"]]
            if participants != ["Ana"]:
                return False, f"Weekend participants expected [Ana], got {participants}"
            if {entity["id"] for entity in doc["state"]["entities"]} != entity_ids:
                return False, "second group changed the entity directory"
            remaining_lisbon = {
                expense["id"] for expense in self.expenses(doc) if expense["ledger_id"] == self.lisbon_id
            }
            if remaining_lisbon != lisbon_expense_ids:
                return False, "Lisbon expenses changed during Weekend creation"
            if any(expense["ledger_id"] == weekend["id"] for expense in self.expenses(doc)):
                return False, "new Weekend group is not expense-free"
            if doc["state"]["session"]["current_ledger"] != weekend["id"]:
                return False, "Weekend did not become current"
            self.weekend_id = weekend["id"]
            return True, f"Weekend id={weekend['id']}, participants=[Ana], Lisbon expenses preserved={len(remaining_lisbon)}"

        create_detail = self.create_group(
            self.change_check(before_create, ["ledger.created"], created, "create Weekend")
        )
        wait_for(self.ocr_check("Weekend", APP_BAR_TITLE, psm=11), timeout=5.0)
        self.dismiss_toast()
        tap_text_retry(
            self.device,
            "Weekend",
            self.ocr_check("Groups", SHEET_TITLE, psm=6),
            APP_BAR_TITLE,
            psm=11,
        )
        image = self.device.capture("21-groups-sheet.png")
        find_text(image, "Lisbon 2026", SHEET_BOTTOM, psm=11)
        find_text(image, "Weekend", SHEET_BOTTOM, psm=11)

        def assert_row_summary(group: str, summary: str) -> None:
            match = find_text(image, group, SHEET_BOTTOM, psm=11)
            row_region = (
                int(image.width * 0.03),
                max(0, int(match.bbox[3] - 5)),
                int(image.width * 0.97),
                min(image.height, int(match.bbox[3] + 170)),
            )
            if not ocr_phrase_present(image, summary, row_region):
                lines = ocr_lines(image, row_region)
                raise E2EFailure(f"{group} row lacks member summary {summary!r}: {[line.text for line in lines]}")

        assert_row_summary("Lisbon 2026", "Ana Cy Dee")
        assert_row_summary("Weekend", "Ana")

        before_switch = self.state()

        def switched(doc: dict) -> tuple[bool, str]:
            if doc["state"]["session"]["current_ledger"] != self.lisbon_id:
                return False, "Lisbon 2026 did not become current"
            remaining_lisbon = {
                expense["id"] for expense in self.expenses(doc) if expense["ledger_id"] == self.lisbon_id
            }
            if remaining_lisbon != lisbon_expense_ids:
                return False, "Lisbon expense IDs changed across group switch"
            if any(expense["ledger_id"] == self.weekend_id for expense in self.expenses(doc)):
                return False, "Weekend gained unexpected expenses"
            if {ledger["display_name"] for ledger in doc["state"]["ledgers"]} != {"Lisbon 2026", "Weekend"}:
                return False, "both group records are not intact"
            return True, f"current=Lisbon 2026; both groups intact; Lisbon expense IDs preserved={len(remaining_lisbon)}"

        switch_detail = tap_text_retry(
            self.device,
            "Lisbon 2026",
            self.change_check(before_switch, [], switched, "switch Weekend to Lisbon 2026"),
            SHEET_BOTTOM,
            psm=11,
        )
        wait_for(self.ocr_check("Lisbon 2026", APP_BAR_TITLE, psm=11), timeout=5.0)
        return f"{create_detail}; title sheet shows both rows with Ana/Cy/Dee and Ana summaries; {switch_detail}"

    def step_p(self) -> str:
        doc = self.state()
        return (
            "forced save-failure injection SKIP on device as requested; recovery paths are core/shell-tested "
            f"outside this pixel run; final JSON readable with {len(doc['state']['ledgers'])} groups"
        )

    def run(self) -> int:
        steps = [
            ("a Home renders", self.step_a),
            ("b Create equal expense", self.step_b),
            ("c Custom split", self.step_c),
            ("d Edit expense", self.step_d),
            ("e Delete expense", self.step_e),
            ("f Balances and Activity tabs", self.step_f),
            ("g Ledger switch regression", self.step_g),
            ("h Dispute Keep and Delete", self.step_h),
            ("i Restart durability", self.step_i),
            ("j Create group atomically", self.step_j),
            ("k Add expense in new group", self.step_k),
            ("l Add new member atomically", self.step_l),
            ("m Rename group", self.step_m),
            ("n Remove member guards", self.step_n),
            ("o Second group and switch", self.step_o),
            ("p Recovery smoke scope", self.step_p),
        ]
        for name, step in steps:
            print(f"RUN {name}", flush=True)
            try:
                detail = step()
            except Exception as error:
                print(f"FAIL {name} — {error}", flush=True)
                try:
                    slug = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")
                    self.device.capture(f"fail-{slug}.png")
                except Exception as capture_error:
                    print(f"FAIL screenshot — {capture_error}", flush=True)
                return 1
            print(f"PASS {name} — {detail}", flush=True)
        print("PASS e2e — all acceptance steps", flush=True)
        return 0


def parse_region(value: Optional[str]) -> Optional[tuple]:
    if not value:
        return None
    parts = tuple(float(part) for part in value.split(","))
    if len(parts) != 4:
        raise argparse.ArgumentTypeError("region must be left,top,right,bottom")
    return parts


def main(argv: Optional[Iterable[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    capture_parser = subparsers.add_parser("screencap")
    capture_parser.add_argument("path", type=Path)

    ocr_parser = subparsers.add_parser("ocr")
    ocr_parser.add_argument("image", type=Path)
    ocr_parser.add_argument("--region", type=parse_region)
    ocr_parser.add_argument("--psm", type=int, default=11)

    text_parser = subparsers.add_parser("find-text")
    text_parser.add_argument("image", type=Path)
    text_parser.add_argument("target")
    text_parser.add_argument("--region", type=parse_region)
    text_parser.add_argument("--psm", type=int, default=11)

    color_parser = subparsers.add_parser("find-color")
    color_parser.add_argument("image", type=Path)
    color_parser.add_argument("color")
    color_parser.add_argument("--region", type=parse_region)
    color_parser.add_argument("--tolerance", type=int, default=12)
    color_parser.add_argument("--min-area", type=int, default=8)
    color_parser.add_argument("--combine", action="store_true")

    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("--state-path", required=True)
    run_parser.add_argument("--shots", type=Path, required=True)

    args = parser.parse_args(argv)
    if args.command == "screencap":
        image = screencap(args.path)
        print(f"{args.path} {image.width}x{image.height}")
        return 0
    if args.command == "ocr":
        for line in ocr_lines(args.image, args.region, psm=args.psm):
            print(line.text)
        return 0
    if args.command == "find-text":
        match = find_text(args.image, args.target, args.region, psm=args.psm)
        print(json.dumps({"text": match.text, "x": match.centroid.x, "y": match.centroid.y, "score": match.score}))
        return 0
    if args.command == "find-color":
        cluster = find_color(
            args.image,
            args.color,
            tolerance=args.tolerance,
            region=args.region,
            min_area=args.min_area,
            combine=args.combine,
        )
        print(json.dumps({"x": cluster.centroid.x, "y": cluster.centroid.y, "area": cluster.area, "bbox": cluster.bbox}))
        return 0
    if args.command == "run":
        return Acceptance(args.state_path, args.shots).run()
    return 2


if __name__ == "__main__":
    sys.exit(main())
