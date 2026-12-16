"""Runs expressions through the real BitBake / OE-core helpers and writes code, the
variables (JSON) and str(result) (or ERROR:<exception>) as TSV, for tests/pyexpr_oracle.rs.

usage: oracle.py <bitbake/lib> <openembedded-core/meta/lib> <out.tsv>
"""
import itertools
import json
import os
import re
import sys

sys.path.insert(0, sys.argv[1])
sys.path.insert(0, sys.argv[2])
import bb  # noqa: E402
import bb.utils  # noqa: E402
import oe  # noqa: E402
import oe.utils  # noqa: E402
import oe.types  # noqa: E402


class D:
    def __init__(self, vars, flags):
        self.vars = vars
        self.flags = flags

    # The signatures of BitBake 2.18 data_smart.py (keyword names matter).
    def getVar(self, var, expand=True, noweakdefault=False, parsing=False):
        return self.vars.get(var)

    def getVarFlag(self, var, flag, expand=True, noweakdefault=False, parsing=False,
                   retparser=False):
        return self.flags.get(var + "[" + flag + "]")

    def expand(self, s, varname=None):
        return re.sub(r"\$\{([^}]+)\}", lambda m: self.vars.get(m.group(1), m.group(0)), s)


VALUES = [None, "", "a", "a b", " a  b\tc ", "x11 wayland opengl", "Yes", "no", "0", "1", "T",
          "maybe", "1.5", "4.10", "10", "2:1.0-r1", "1.0~rc1", "lib32-zlib-native", "b a"]
CHECKS = ["'a'", "'a b'", "'b c'", "''", "'x11 opengl'", "'zz'", "['a', 'b']", "[]", "['a', 1]",
          "None", "1", "'a a'"]

codes = []
for c in CHECKS:
    codes.append(f"bb.utils.contains('V', {c}, 'yes', 'no', d)")
    codes.append(f"bb.utils.contains_any('V', {c}, 'yes', 'no', d)")
    codes.append(f"bb.utils.filter('V', {c}, d)")
    codes.append(f"oe.utils.both_contain('V', 'W', {c}, d)")
    codes.append(f"oe.utils.all_distro_features(d, {c})")
    codes.append(f"oe.utils.any_distro_features(d, {c}, 'y', falsevalue='n')")
for chk in ["'a'", "''", "'1'", "'no'", "None"]:
    codes.append(f"oe.utils.conditional('V', {chk}, 'T', 'F', d)")
codes += [
    "bb.utils.to_boolean(d.getVar('V'))",
    "bb.utils.to_boolean(d.getVar('V'), 'dflt')",
    "oe.utils.vartrue('V', 'T', 'F', d)",
    "oe.utils.ifelse(d.getVar('V'))",
    "oe.utils.ifelse(d.getVar('V'), 'T', iffalse='F')",
    "oe.utils.less_or_equal('V', '4.5', 'T', 'F', d)",
    "oe.utils.less_or_equal('V', 2, 'T', 'F', d)",
    "oe.utils.version_less_or_equal('V', '4.9', 'T', 'F', d)",
    "oe.utils.version_less_or_equal('V', '1.0', 'T', 'F', d)",
    "bb.utils.vercmp_string(d.getVar('V'), d.getVar('W'))",
    "oe.utils.prune_suffix(d.getVar('V'), ['-native', 'b'], d)",
    "oe.utils.prune_suffix(d.getVar('V'), d.getVar('W').split(), d)",
    "oe.utils.set_difference('V', 'W', d)",
    "oe.utils.filter_default_features('X', d)",
    "d.getVar('V') or 'none'",
    "d.getVar('V') and 'set'",
    "not d.getVar('V')",
    "'T' if d.getVar('V') else 'F'",
    "'T' if d.getVar('V') == 'a' else 'F'",
    "d.getVar('V') != d.getVar('W')",
    "'a' in d.getVar('V')",
    "'a' in d.getVar('V').split()",
    "'a' not in d.getVar('V').split()",
    "d.getVar('V').split()",
    "' '.join(d.getVar('V').split())",
    "'-'.join(d.getVar('V'))",
    "d.getVar('V').split('a')",
    "d.getVar('V').split(' ')[0]",
    "d.getVar('V').split()[-1]",
    "d.getVar('V').strip()",
    "d.getVar('V').strip(' a')",
    "d.getVar('V').replace(' ', '_')",
    "d.getVar('V').replace('', '.')",
    "d.getVar('V').startswith('a')",
    "d.getVar('V').endswith('b')",
    "d.getVar('V').lower() + d.getVar('V').upper()",
    "len(d.getVar('V'))",
    "len(d.getVar('V').split())",
    "['', 'yes:'][d.getVar('V') != '']",
    "['n', 'y'][bool(d.getVar('V'))]",
    "d.getVar('V') + d.getVar('W')",
    "d.getVar('V') == d.getVar('W') == 'a'",
    "d.getVarFlag('V', 'f')",
    "d.expand('${V}-${W}')",
    "d.getVar('V', True)",
    "d.getVar('V', expand=True)",
    "bb.utils.contains('V', 'a', True, False, d)",
    "bb.utils.contains('V', 'a', 1, 0, d)",
    "bb.utils.contains(variable='V', checkvalues='a', truevalue='T', falsevalue='F', d=d)",
    "d.getVar('V').replace('a', 'b', 1)",
    "None",
    "True and 'x'",
    "0 or ''",
    "-1",
    "[1, 2][-1]",
    "'-%s' % d.getVar('V')",
    "'%s:%s' % (d.getVar('V'), d.getVar('W'))",
    "'%d' % len(d.getVar('V'))",
    "'%s%%' % d.getVar('V')",
    "('-%s' % d.getVar('V').split()[-1].replace('a', 'z')) if (d.getVar('V') != '') else ''",
    "'%s' % (d.getVar('V'),)",
    "'%s %s' % d.getVar('V')",
    "[d.getVar('W'), d.getVar('V')][bool(d.getVar('V'))].replace('-', '_')",
    "bool(d.getVar('V'))",
    "bool()",
    "len(obj=d.getVar('V'))",
    "bool(x=d.getVar('V'))",
    "d.getVar(var='V')",
    "bb.utils.to_boolean(string=d.getVar('V'))",
]

codes += [
    "[x for x in d.getVar('V')]",
    "' '.join([x + '1' for x in d.getVar('V').split() if x != 'a'])",
    "' '.join(x for x in d.getVar('V').split())",
    "any(x == 'a' for x in d.getVar('V').split())",
    "all(x for x in d.getVar('V').split(' '))",
    "' '.join(sorted(d.getVar('V').split()))",
    "''.join(list(d.getVar('V')))",
    "d.getVar('V')[0]",
    "d.getVar('V')[::-1]",
    "d.getVar('V').split()[::-1][0]",
    "d.getVar('V') is None",
    "d.getVar('V') is not None and 1",
    "len(d.getVar('V')) - 2",
    "str(d.getVar('V'))",
    "str(True) + str(3)",
    "f\"{d.getVar('V')}x\"",
    "f'{1}{{}}'",
    "r'\\d' + d.getVar('V')",
    "'{}-{}'.format(d.getVar('V'), d.getVar('W'))",
    "'{}'.format()",
    "'{0}'.format(d.getVar('V'))",
    "'}'.format(1)",
    "d.getVar('V').lstrip('a')",
    "d.getVar('V').rstrip()",
    "'|'.join(d.getVar('V').split(' ', 1))",
    "'|'.join(d.getVar('V').rsplit(' ', 1))",
    "'|'.join(d.getVar('V').split(' ', 0))",
    "'|'.join(d.getVar('V').rsplit('.', 0))",
    "'|'.join(d.getVar('V').rsplit('.'))",
    "'|'.join(d.getVar('V').rsplit())",
    "'|'.join(d.getVar('V').partition(' '))",
    "'|'.join(d.getVar('V').rpartition(' '))",
    "d.getVar('V').find('a')",
    "d.getVar('V').count('a')",
    "d.getVar('V').removeprefix('lib32-')",
    "d.getVar('V').removesuffix('-native')",
    "d.getVar('V').isdigit()",
    "d.getVar('V').startswith(('a', 'x'))",
    "d.getVar('V').endswith(())",
    "d.getVar('V') in ('a', '1')",
    "('a', 'b')[0]",
    "('a', 'b')[1:][0]",
    "('a',) + ('b',) == ('a', 'b')",
    "('a',) == ['a']",
    "(d.getVar('V'), d.getVar('W'))[bool(d.getVar('V'))]",
    "os.path.basename(d.getVar('V'))",
    "unknown_name",
    "[d for d in 'ab']",
    "' '.join('ti/%s' % d for d in (d.getVar('V') or '').split())",
    "[d.upper() for d in (d.getVar('V') or '').split() if d != 'a' if d]",
    "[[d + 'x' for d in d] for d in (d.getVar('V') or '').split()]",
    "[[d + x for x in 'ab'] for d in (d.getVar('V') or '').split()]",
    "[x + d.getVar('V') for x in [d for d in 'ab']]",
    "(d.getVar('V') or '') + ''.join([d for d in 'ab']) + (d.getVar('W') or '')",
    "[d.getVar('V') for d in 'ab']",
    "[f'{d}' for d in 'ab']",
    "''.join([x for x in 'ab' for y in 'cd'])",
]
PATHS = ["", "/", "//", "///", "a", "/a", "a/", "//a//b/", "a/../b", "../a", "/../a", "a/..", "./a/.",
         "//..//a", "a/b/../../..", "/a/b/../c"]
for p in PATHS:
    for f in ["normpath", "dirname", "basename", "isabs"]:
        codes.append(f"os.path.{f}('{p}')")
    codes.append(f"os.path.join('{p}', 'b', '')")
    codes.append(f"os.path.join('a', '{p}', 'c')")

# The class functions of defs.py, called as `${@f(d)}`.
defs_text = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "defs.py")).read()
defs = {"bb": bb, "oe": oe, "os": os}
exec(compile(defs_text, "defs.py", "exec"), defs)
called = re.findall(r"^def (\w+)\(d\):", defs_text, re.M)
codes += [f + "(d)" for f in called]
codes += ["f_no_d()", "f_missing(d)", "f_helper('a', suffix='b', text='c')", "f_helper(suffix='b')",
          "f_helper(text=d.getVar('V'), suffix='b')", "'%s' % f_prefix(d)"]

out = open(sys.argv[3], "w")
pairs = list(itertools.product(VALUES, ["a b", None, "", "a", "2:1.0-r0", "4.9"]))
out.write("#V\t" + "\t".join(json.dumps(v) for v, _ in pairs) + "\n")
out.write("#W\t" + "\t".join(json.dumps(w) for _, w in pairs) + "\n")
for code in codes:
    row = [code]
    for v, w in pairs:
        vars = {"DISTRO_FEATURES": "a x11 opengl", "MLPREFIX": "lib32-",
                "X_DEFAULTS": "c a b a", "X_OPTED_OUT": "b"}
        if v is not None:
            vars["V"] = v
        if w is not None:
            vars["W"] = w
        flags = {"V[f]": v} if v is not None else {}
        d = D(vars, flags)
        try:
            ctx = dict(defs, d=d)
            r = str(eval(compile(code.strip(), "<expansion>", "eval"), ctx, {"d": d}))
        except Exception as e:  # noqa: BLE001
            r = "ERROR:" + type(e).__name__
        # str(result) as a JSON string (tabs and newlines escaped), or ERROR:<exception>.
        row.append(r if r.startswith("ERROR:") else json.dumps(r))
    out.write("\t".join(row) + "\n")
out.close()
