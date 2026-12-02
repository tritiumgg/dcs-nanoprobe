"""Write mission-file probe variants of a template: the same .miz with only
`mission.start_time` changed.

    python variants.py <template.miz> <out dir>

Writes `<out dir>/np-mf-a.miz` (start 28800, 08:00), `np-mf-b.miz` (50400,
14:00) and `np-mf-c.miz` (64800, 18:00). Every other member is copied as it is.
"""

import re
import sys
import zipfile
from pathlib import Path

STARTS = {"np-mf-a.miz": 28800, "np-mf-b.miz": 50400, "np-mf-c.miz": 64800}
START = re.compile(rb'(\n\t\["start_time"\] = )\d+(,)')


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    template, out = Path(sys.argv[1]), Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(template) as src:
        members = [(info, src.read(info)) for info in src.infolist()]
    for name, start in STARTS.items():
        with zipfile.ZipFile(out / name, "w", zipfile.ZIP_DEFLATED) as dst:
            for info, data in members:
                if info.filename == "mission":
                    data, n = START.subn(rb"\g<1>%d\g<2>" % start, data)
                    if n != 1:
                        print(f"{template}: {n} start_time lines, want 1", file=sys.stderr)
                        return 1
                dst.writestr(info, data)
    return 0


if __name__ == "__main__":
    sys.exit(main())
