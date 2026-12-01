"""Guiding statistics of one guiding section of a guider guide log (PHD2's format).

Usage: guide-stats.py [--scale ARCSEC_PER_PX] LOG SECTION [FROM TO]

SECTION counts the log's "Guiding Begins" sections from 1. FROM and TO
limit the rows to those seconds since the section began, as the log's
Time column gives them. The errors are the RARawDistance and
DECRawDistance columns, each axis's error before correction, and the RMS
is about the lock, as the guider's own statistics take it
(docs/services/guider.md, Statistics). The pixel scale is the section
header's, which the log rounds to two places, unless --scale gives it. The correlation of each frame's error with the next
frame's, over the steps in the window, is near 0 when each correction
takes out what the frame measured. It is negative when corrections
overshoot, and strongly positive when they fall behind a drift.
"""
import math
import re
import sys


def main():
    args = sys.argv[1:]
    scale = None
    if args[:1] == ["--scale"]:
        scale, args = float(args[1]), args[2:]
    path, section = args[0], int(args[1])
    window = (float(args[2]), float(args[3])) if len(args) > 3 else None
    lines = open(path, encoding="ascii").read().splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith("Guiding Begins at")]
    body = lines[starts[section - 1]:]
    end = next((i for i, line in enumerate(body) if line.startswith("Guiding Ends")), len(body))
    body = body[: end + 1]
    if scale is None:
        scale = float(re.search(r"Pixel scale = ([0-9.]+)", "\n".join(body)).group(1))
    heading = next(i for i, line in enumerate(body) if line.startswith("Frame,Time,mount"))
    names = body[heading].split(",")
    steps, drops, notes = [], 0, []
    inside = lambda t: window is None or window[0] <= t <= window[1]
    last = 0.0
    for line in body[heading + 1:]:
        if not line[:1].isdigit():
            if (line.startswith("INFO") or line.startswith("Guiding Ends")) and inside(last):
                notes.append(f"after {last:.1f} s: {line}")
            continue
        fields = line.split(",")
        t = last = float(fields[1])
        if not inside(t):
            continue
        if fields[2] == '"DROP"':
            drops += 1
            continue
        steps.append(dict(zip(names, fields)))
    print(body[0] + (f", seconds {window[0]:g} to {window[1]:g}" if window else ""))
    print(f"pixel scale {scale}\"/px")
    if not steps:
        print(f"guide steps 0, star-lost frames {drops}")
        for note in notes:
            print("  " + note)
        return
    ra = [float(s["RARawDistance"]) for s in steps]
    dec = [float(s["DECRawDistance"]) for s in steps]
    times = [float(s["Time"]) for s in steps]

    def rms(values):
        return math.sqrt(sum(v * v for v in values) / len(values))

    def pulses(duration, direction, a, b):
        sent = [int(s[duration]) for s in steps if s[duration] and int(s[duration]) > 0]
        count = lambda d: sum(1 for s in steps if s[direction] == d)
        median = sorted(sent)[len(sent) // 2] if sent else 0
        return f"{len(sent)} ({a} {count(a)}, {b} {count(b)}), median {median} ms, longest {max(sent, default=0)} ms"

    print(f"guide steps {len(steps)} from {times[0]:.1f} s to {times[-1]:.1f} s, star-lost frames {drops}")
    for name, values in (("RA ", ra), ("Dec", dec)):
        print(f"{name} rms {rms(values):.3f} px = {rms(values) * scale:.2f}\", largest {max(map(abs, values)) * scale:.2f}\"")
    total = math.hypot(rms(ra), rms(dec))
    print(f"total rms {total:.3f} px = {total * scale:.2f}\"")
    for name, values in (("RA ", ra), ("Dec", dec)):
        mean = sum(values) / len(values)
        dev = [v - mean for v in values]
        spread = sum(d * d for d in dev)
        if len(values) < 2 or spread == 0:
            print(f"{name} error, frame to the next: too few steps for a correlation")
            continue
        r1 = sum(a * b for a, b in zip(dev, dev[1:])) / spread
        print(f"{name} error, frame to the next: correlation {r1:+.2f}")
    print("RA pulses " + pulses("RADuration", "RADirection", "W", "E"))
    print("Dec pulses " + pulses("DECDuration", "DECDirection", "N", "S"))
    snr = [float(s["SNR"]) for s in steps]
    mass = [float(s["StarMass"]) for s in steps]
    print(f"SNR {min(snr):.0f} to {max(snr):.0f}, star mass {min(mass):.0f} to {max(mass):.0f}")
    for note in notes:
        print("  " + note)


main()
