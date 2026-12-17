"""Runs the calls `live_defs` of tests/pyexpr_oracle.rs evaluated, with python, and compares.

usage: defs_check.py <bitbake/lib> <openembedded-core/meta/lib> <results.json>

Only functions the interpreter went through to the end are run, and an audit hook refuses
what they may not do: open files to write, start programs, use the network.
"""
import json
import os
import re
import sys

sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[2])
import bb  # noqa: E402
import bb.data  # noqa: E402
import bb.utils  # noqa: E402
import oe  # noqa: E402
import oe.utils  # noqa: E402

rows = json.load(open(sys.argv[3]))


class D:
    def __init__(self, reads):
        self.reads = reads

    def getVar(self, var, expand=True):
        return self.reads[var]

    def getVarFlag(self, var, flag, expand=True):
        return self.reads[var + "[" + flag + "]"]

    def expand(self, s, varname=None):
        return re.sub(r"\$\{([^}]+)\}",
                      lambda m: m.group(0) if self.reads[m.group(1)] is None else self.reads[m.group(1)], s)


def refuse(event, args):
    if event.startswith(("subprocess.", "socket.", "shutil.", "os.", "urllib.")) or (
            event == "open" and args[1] not in ("r", "rb", None)):
        raise RuntimeError("refused: " + event)


sys.addaudithook(refuse)
wrong = 0
for row in rows:
    ctx = {"bb": bb, "oe": oe, "os": os}
    classes = row["classes"]
    bb.data.inherits_class = lambda klass, d: classes[klass]
    try:
        for text in row["defs"].values():
            exec(compile(text, row["file"], "exec"), ctx)
        r = str(eval(row["code"], dict(ctx, d=D(row["reads"])) | {}, {}))
    except Exception as e:  # noqa: BLE001
        r = "ERROR:" + repr(e)
    if r != row["value"]:
        wrong += 1
        if wrong < 20:
            print(row["file"], row["code"], row["reads"], "python", repr(r), "sous-chef", repr(row["value"]))
print(len(rows), "calls of", len({(r["file"], r["code"].split("(")[0]) for r in rows}), "functions,", wrong, "wrong")
sys.exit(wrong > 0)
