"""Star shapes across a QHY600M frame, from rp's measure_stars answer.

Usage: star-shapes.py LABEL ANSWER

ANSWER is the JSON-RPC answer of rp's measure_stars for one frame, called
with min_area 5 and max_area 2000. The frame is cut into nine equal parts,
three across and three down, the first row the top of the frame as rp
reads it. Each part gives the median eccentricity and FWHM of its stars of
signal-to-noise 30 or more, and how many there are.
"""
import json
import statistics
import sys

WIDTH, HEIGHT = 9576, 6384
SCALE = 1.463  # arcseconds per pixel: 3.76 um at 530 mm

label, path = sys.argv[1], sys.argv[2]
raw = open(path).read()
answer = json.loads(raw[raw.index("{"): raw.rindex("}") + 1])
result = json.loads(answer["result"]["content"][0]["text"])
stars = [
    s for s in result["stars"]
    if s.get("eccentricity") is not None and s.get("fwhm") and s.get("snr", 0) >= 30
]
parts = {}
for s in stars:
    column = min(int(3 * s["x"] / WIDTH), 2)
    row = min(int(3 * s["y"] / HEIGHT), 2)
    parts.setdefault((row, column), []).append(s)
print(
    f"{label}: {result['star_count']} stars, median FWHM {result['median_fwhm']:.2f} px "
    f"({result['median_fwhm'] * SCALE:.1f}\"); {len(stars)} of SNR >= 30, median eccentricity "
    f"{statistics.median(s['eccentricity'] for s in stars):.2f}"
)
print("  eccentricity / FWHM px / stars, by ninth of the frame:")
for row in range(3):
    cells = []
    for column in range(3):
        cell = parts.get((row, column), [])
        if cell:
            cells.append(
                f"{statistics.median(s['eccentricity'] for s in cell):.2f} / "
                f"{statistics.median(s['fwhm'] for s in cell):.2f} / {len(cell):>4}"
            )
        else:
            cells.append("        -         ")
    print("    " + "    ".join(cells))
