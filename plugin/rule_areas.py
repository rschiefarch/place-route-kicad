# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Rule areas (keep-outs) that belong to a part, for parts_export.py and apply_placement.py.

A rule area belongs to
  1. the footprint positioned inside the area's box, nearest its middle (a fiducial's clear area, a keep-out
     drawn round a module); or, if there is none,
  2. the footprint whose reference is one of the words of the area's name (FIDUCIAL_CLEAR_FID3 -> FID3).
     Such an area has lost its part (an older version of this plugin moved the part and left the area
     behind), so it is put back with its middle on the part.
An area with neither stays where it is on the sheet."""
import re
from pcbnew import VECTOR2I


def owners(board):
    """[(zone, footprint)] for every rule area that belongs to a part; areas found by name are first moved
    back onto their part. Also returns the number of areas that belong to none."""
    fps = list(board.GetFootprints())
    by_ref = {f.GetReference(): f for f in fps}
    out, loose = [], 0
    for z in board.Zones():
        if not z.GetIsRuleArea(): continue
        zb = z.GetBoundingBox(); c = zb.GetCenter(); best = None
        for f in fps:
            p = f.GetPosition()
            if zb.GetLeft() <= p.x <= zb.GetRight() and zb.GetTop() <= p.y <= zb.GetBottom():
                d = (p.x - c.x) ** 2 + (p.y - c.y) ** 2
                if best is None or d < best[0]: best = (d, f)
        if best: out.append((z, best[1])); continue
        named = [by_ref[t] for t in re.split(r'[^A-Za-z0-9]+', z.GetZoneName() or '') if t in by_ref]
        if len(named) == 1:
            p = named[0].GetPosition()
            z.Move(VECTOR2I(p.x - c.x, p.y - c.y))
            out.append((z, named[0]))
        else: loose += 1
    return out, loose
