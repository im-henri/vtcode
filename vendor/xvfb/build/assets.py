"""Generate a read-only table and a matching section of the static Xvfb."""
import json
from pathlib import Path

root = Path("data")
with open("assets.S", "w") as data, open("assets.inc", "w") as index:
    print('.section .rodata\n.global vtcode_data\nvtcode_data:', file=data)
    offset = 0
    for path in sorted(root.rglob("*"), key=str):
        if not path.is_file():
            continue
        size = path.stat().st_size
        name = json.dumps("/vtcode/" + str(path.relative_to(root)))
        print(f"    {{{name}, {offset}, {size}}},", file=index)
        print(f".incbin {json.dumps(str(path))}", file=data)
        offset += size
    print('.section .note.GNU-stack,"",@progbits', file=data)
