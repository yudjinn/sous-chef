# BitBake semantics we reproduce

This is the reference for the parser, the workspace code, the evaluator and lint. It is a
working summary, not the authority. **When a case is not covered here or you are unsure,
check the BitBake User Manual ("Syntax and Operators") or the BitBake source
(`lib/bb/parse/`, `lib/bb/data_smart.py`), then add what you learned to this file, under its
topic.** Each rule says where it was checked: "BitBake master (2026-11)" is the master branch
of mid-November 2026 (commit `5495a547`, 2026-11-16, unless another commit is named); "BitBake
2.18.0" is the release in the live environment (`6e260eb6`, live-environment.md), where
"live" or "observed" means seen in real output there. Items marked *verify* were written
from memory or taken from documentation and are not confirmed; they are listed again at the
end ("Not yet verified").

## File kinds

| Extension | Kind | Notes |
|---|---|---|
| `.bb` | Recipe | Name is `<pn>_<pv>.bb`. No underscore means `PV = "1.0"`. `PN` and `PV` come from the file name. |
| `.bbappend` | Append | Applies to the recipe with the same name. `%` is a wildcard for the rest of the version: `busybox_1.%.bbappend`, `busybox_%.bbappend`. |
| `.inc` | Include | Pulled in by `require` / `include`. Any path, any content. |
| `.bbclass` | Class | Pulled in by `inherit` (recipe) or `INHERIT` (global). |
| `.conf` | Configuration | Only assignments, `include`/`require`, `export`; no functions or tasks. |

## Statements

Lines ending in `\` continue on the next line. `#` starts a comment at the start of a line
(a `#` inside a quoted value is part of the value; a comment line inside a continued
assignment is a known source of warnings).

### Lines

Checked against the BitBake source, `master` as of 2026-11 (`lib/bb/parse/parse_py/BBHandler.py`
`get_statements` / `feeder`, `ConfHandler.py` `handle` / `feeder`). This is what `src/parse`
reproduces:

- Files are read in Python text mode (universal newlines: `\n`, `\r\n` and a lone `\r` all
  end a line) and **every physical line is right-stripped** (`str.rstrip()`) before anything
  else. So `\r`, trailing blanks, and **trailing whitespace after a `\`** are removed first:
  `VAR = "a \   ` + newline **does continue** onto the next line. (The milestone text said it
  does not; the source says it does. We still emit a diagnostic because it is misleading.)
- Continuation: a line whose stripped text ends in `\` is joined to the next one with the `\`
  removed and nothing inserted (the next line's leading whitespace is kept). A `\` on the
  last line of the file leaves "unparsed lines": an error.
- Comments: only a `#` in **column 0** starts a comment. An indented `   # x` is *not* a
  comment to BitBake: it reaches the assignment regex and fails with "unparsed line". We treat
  it as a comment and emit a diagnostic. A comment line ending in `\` continues onto the next
  line, which must also be a comment; a comment line inside a continued non-comment statement,
  or a comment continued onto a non-comment line, is a fatal error.
- Leading whitespace before any statement (`  VAR = "x"`) is an "unparsed line" error.
- A UTF-8 BOM is not stripped (the file is opened without `utf-8-sig`), so line 1 of a file
  with a BOM fails to parse in BitBake. We strip it and emit a diagnostic.
- Function bodies are collected before continuation and comment handling: inside a body, `\`
  does not join and `#` is body text. The body ends at the first line that is exactly `}`
  after right-stripping (so `}   ` closes it, `  }` does not). End of file inside a body is
  an error ("Shell function ... is never closed").
- `def` bodies: after a line matching `def\s+(\w+).*:`, every following line that starts
  with whitespace, is empty, **or starts with `#`** belongs to the body; the first other line
  ends it and is parsed normally. (We leave trailing blank and comment lines out of the
  reported body span.)
- Function header regex: `(((python(?=(\s|\()))|(fakeroot(?=\s)))\s*)*([\w.\-+{}$:]+)?\s*\(\s*\)\s*{$`.
  Anonymous functions (no name, or `__anonymous`) are always python (`MethodNode.eval`), so
  `fakeroot () {` is anonymous python too.

### Statement order and the assignment regex

Statement match order (first match wins): function header, `def`, `EXPORT_FUNCTIONS`,
`addtask`, `deltask`, `addhandler`, `inherit`, `inherit_defer` (BBHandler), then assignment,
`include`, `require`, `include_all`, `export VAR`, `unset VAR`, `unset VAR[flag]`, `addpylib`
(base configuration only), `addfragments` (ConfHandler, any file; see "Configuration
fragments"); anything else is "unparsed line".
Consequences: `include = "x"` is an assignment, `inherit = "x"` inherits `= "x"`. Every
keyword needs whitespace after it (`inherit_deferred = "1"` is an assignment). `.conf` files
use only the ConfHandler part (no functions, `inherit`, `addtask`...); `parse()` does not know
the file kind and applies the full order to every file.

Assignment regex (`__config_regexp__`, reproduced exactly including backtracking order):
`^(export\s+)?([a-zA-Z0-9\-_+.${}/~:]*?)(\[([a-zA-Z0-9\-_+.][a-zA-Z0-9\-_+.@/]*)\])?\s*(:=|\?\?=|\?=|\+=|=\+|=\.|\.=|=)\s*(?!'[^']*'[^']*'$)(?!"[^"]*"[^"]*"$)(['"])(.*)\7$`.
So the value runs to the **last** character of the line, which must be the opening quote
character (`A = "x" # c` is an error; `A = "a" "b"` has value `a" "b`); a value with exactly
three quotes of one kind is rejected; names cannot contain spaces (so no `${@...}` with spaces
in a name); an empty name is an error. `export VAR` and `unset VAR` names use the same
character set without `:`; an `unset` flag must be at least two characters.

### Assignments

```
VAR = "value"          set
VAR ?= "value"         set if VAR is not set at this point of parsing
VAR ??= "value"        weak default: used at the end of parsing if nothing else set it;
                       the last ??= wins
VAR := "value"         set, expanding the value immediately
VAR += "value"         append with a space, at parse time
VAR =+ "value"         prepend with a space, at parse time
VAR .= "value"         append without a space, at parse time
VAR =. "value"         prepend without a space, at parse time
VAR[flag] = "value"    set a flag (all operators allowed)
export VAR = "value"   also export to task environments
export VAR             export an existing variable
unset VAR              / unset VAR[flag]
```

Values are quoted with `"` or `'`. Variable names may contain `${...}` (e.g.
`FILES:${PN}-dev`).

### Overrides

```
VAR:append = " x"      appended when the variable is expanded; NO space is added
VAR:prepend = "x "     prepended when expanded; NO space is added
VAR:remove = "x"       removes whitespace-separated items when expanded; applied last
VAR:foo = "x"          if "foo" is in OVERRIDES, this replaces VAR
VAR:append:foo = " x"  appended to VAR only if "foo" is in OVERRIDES
VAR:foo:append = " x"  appended to the variable VAR:foo (which then replaces VAR if foo is active)
VAR:foo += "x"         operates on VAR:foo at parse time; it does NOT append to VAR
                       (if VAR:foo was unset, VAR:foo becomes " x", leading space included)
```

`OVERRIDES` is a colon-separated list. **Entries to the right have higher priority.** For a
variable with several active override variants, the one whose override is furthest right in
`OVERRIDES` wins. Multiple overrides can be chained (`VAR:a:b`); all must be active.

Finalisation order for a variable: choose the winning override variant (or the plain value),
then apply every active `:append`, then every active `:prepend`, then expand, then apply every
active `:remove`.

Checked against BitBake master (2026-11), `lib/bb/data_smart.py` (`getVarFlag`,
`setVar`, `_setvar_update_overrides`, `need_overrides`, `delVar`, `renameVar`) and
`lib/bb/parse/ast.py` (`DataNode.eval`, `finalize`), `lib/bb/data.py` (`expandKeys`). This is
what `src/eval/overrides.rs` and `src/eval/datastore.rs` reproduce:

- **Storage.** A name containing `:append`, `:prepend` or `:remove` is not a variable. The
  regex `(?P<base>.*?)(?P<keyword>:append|:prepend|:remove)(:(?P<add>[^A-Z]*))?$` splits it:
  `VAR:append:a:b = " x"` adds `(" x", "a:b")` to the append list of `VAR`; `VAR:a:append`
  adds `(" x", none)` to the list of `VAR:a`. Any other name with `:` is an ordinary variable
  that is also registered as a *variant* of each shorter name, from the right, while the
  override text starts with `[a-z0-9]` (`VAR:a:b` is a variant of `VAR:a` with `b` and of
  `VAR` with `a:b`; `VAR:Foo:bar` only of `VAR:Foo`; `FILES:${PN}-dev` of nothing until its
  name is expanded). `VAR:a:append` alone also registers `VAR:a` as a variant of `VAR`, so
  with `a` active it replaces `VAR` even though `VAR:a` has no value of its own (the result
  is just the appended text).
- **Variant selection.** A variant is active if its override is in `OVERRIDES`, or, chained,
  every element is. BitBake then runs this loop over the active ones (`active` maps override
  -> variant name, in registration order):

  ```
  while modified:
      for o in OVERRIDES (left to right):
          for a in active: if a ends with ":"+o: rename a to a.replace(":"+o, "")  (modified)
                           elif a == o: match = active[a]; delete a
  ```

  The last match wins: in practice the override furthest right in `OVERRIDES`, and a chained
  variant (`VAR:a:b`) beats its prefix (`VAR:a`) whatever the order of `a` and `b`. The
  winner's value is computed recursively (its own variants, appends, prepends). If it has no
  value at all, the plain value of `VAR` is used. The plain value falls back to the last `??=`.
- **Append / prepend order.** Appends first, each active one
  concatenated at the end in the order recorded; then prepends, each active one concatenated
  at the front in the order recorded, so the **last** `:prepend` ends up leftmost. Both work
  on the unexpanded text. An append / prepend condition (`:append:a:b`) needs every element
  in `OVERRIDES`. `:append` on a variable with no value gives just the appended text.
- **Remove.** Only if the expanded value is non-empty: each active `:remove` value is
  expanded and split on whitespace; the value is split on single whitespace characters
  (keeping them) and every word equal to a remove word is dropped, so `"a x b"` minus `x` is
  `"a  b"` (two spaces). A winning variant's own removes are carried to the end, but only
  those that removed something from the variant's own value.
- **`OVERRIDES`** is expanded once with no overrides active, then again with that result.
  If the two differ, BitBake stops ("could not be expanded into a stable state"). An empty
  entry (`a::b`) is kept by BitBake; it only matters for an empty condition element.
- **Parse time.** `=` (and every other operator) during parsing does **not** clear
  appends, prepends, removes or variants (`setVar(..., parsing=True)`); `VAR:append = " x"`
  before `VAR = "a"` still gives `"a x"`. `VAR:foo:append` with `foo` inactive is ignored;
  `VAR:append:foo` with `foo` inactive too.
  A plain `setVar` outside parsing (`parsing` not set, as `expandVarref('LAYERDIR')` does
  after each `layer.conf`) does the opposite: it deletes the variable's pending
  `:append` / `:prepend` / `:remove` lists and its active override variants, so the value
  stored is the folded one (BitBake 2.18.0 `data_smart.py` `setVar`).

### Splitting list values

BitBake splits a value only **after** expanding it, python included: `need_overrides`
(`lib/bb/data_smart.py`, BitBake 2.18.0) does `self.overrides = (self.getVar("OVERRIDES")
or "").split(":")`; list consumers do `(d.getVar("DEPENDS") or "").split()`
(`ast.handleVirtRecipeProviders`, `taskdata`, OE-core's `base.bbclass` for `PACKAGECONFIG`,
whose flags it splits with `flagval.split(",")` after `getVarFlags` expanded them). The
`${@...}` has been run by then, so no python text is ever split. A static value can still
hold `${@...}` (or an undefined `${VAR}`): OE-core's `MACHINEOVERRIDES` for ti33x is
`${@['', 'ti-soc:ti33x:'][...]}dogbonedark`, curl's `DEPENDS:append:class-target` is
`${@bb.utils.contains('PTEST_ENABLED', '1', ' openssl-native', '', d)}`, libglvnd's
`PROVIDES` is four such expressions. Splitting that text gives fragments (`'',`, `']['ti-soc`)
that are not words of the real value.

sous-chef splits every value with one tokeniser, `src/parse/words.rs`: a `${...}` group is
opaque (braces nest; inside `${@...}` a quoted string is skipped, so a brace in a string
does not end it; unterminated, it runs to the end), so whitespace, `:` and `,` inside it do
not split. A word or entry that holds a group is **unevaluated**: it stands for text that is
not known (any number of real words, possibly none), it is shown as what it is (abbreviated
`${@name(...)}` in tables), and it is never an override name (`DataStore::overrides` leaves
it out; `override_entries` lists it), a dependency, a provider, a package or a
`PACKAGECONFIG` option. `:remove` matching uses the same split, so a remove word is never
matched against a fragment. (BitBake's own regex for the end of `${@...}`,
`\$\{@(?:\{.*?\}|.)+?\}`, stops at the first `}` that does not close a one-level `{...}`;
for the python OE-core writes the two agree.) Used by `eval/overrides.rs`,
`eval/providers.rs`, `eval/replay.rs` (`INHERIT`, `BB_DEFER_BBCLASSES`, the
`BB_RECIPE_VIRTUAL_PROVIDERS` rewrite, which keeps an expression whole when it joins the
words again), `index/scan.rs` (`provides` and `depends` rows, the `PACKAGECONFIG` build
field), the `overrides` and `deps` tools, and (w6) every lint rule that splits a value
(`SRC_URI` entries, `inherit` / `INHERIT` class lists, `BBCLASSEXTEND`, the `*OVERRIDES`
values `KnownOverrides` reads, task names, the words of `bblayers.conf` lines). The known
set of `override/dead` (and the `overrides` tool's dead view) takes candidate names from
`words::visible_text`: the text outside `${...}` and, inside `${@...}`, only its quoted
strings (the values python may add, `'armv7a:'`), never the python code (`bb`, `utils`,
`d`).

### Datastore

Checked against `ast.py` `DataNode.eval` and `data_smart.py`, BitBake master (2026-11):

- `?=`, `+=`, `=+`, `.=`, `=.` read the current value of **exactly the name written**
  (`getVar(key, expand=False, noweakdefault=True, parsing=True)`): no overrides, no appends,
  and a `??=` default does not count. So `VAR:foo += "x"` builds on `VAR:foo` only, and
  `A ??= "w"` then `A += "x"` gives `" x"`.
- `+=` / `=+` always insert the space: on an unset variable `A += "x"` stores `" x"` and
  `A =+ "x"` stores `"x "`. `.=` / `=.` add nothing.
- `?=` on a variable that has a value re-stores the same value (no effect).
- `??=` stores a separate default (`_defaultval`); the last one wins; it is used only when the
  variable has no plain value at the end.
- **`??=` on an override name takes part in the override selection.** `setVarFlag(var,
  "_defaultval", ...)` runs `_setvar_update_overrides(var)` when `var` has a `:`, as
  `setVar` does, and `getVarFlag` of the selected variant falls back to its `_defaultval`, so
  `PACKAGECONFIG:class-target ??= "readline gdbm"` (Kirkstone's `python3_3.10.20.bb`) is the
  target recipe's `PACKAGECONFIG`. `data_smart.py` on branches `2.0`, `2.8` and `2.18`;
  confirmed by `bitbake -e python3` on Kirkstone (acc-releases).
- `:=` expands the value immediately against a copy of the current datastore (overrides and
  appends included). Undefined references stay as `${X}` text and can still expand later.
- `VAR:append += "x"` is legal (with a warning) and appends `" x"`: the current value of the
  name `VAR:append` is always unset.
- Flags (`VAR[f] op "v"`) take every operator; they have no overrides or appends of their own.
  `VAR[f] ??= "v"` is a separate flag default. `export VAR = ...` sets the `export` flag.
- `unset VAR` (`delVar`) clears the value, the default, every flag and the append / prepend /
  remove lists of `VAR`, and drops `VAR`'s variant registrations (`VAR:foo` keeps its value
  but no longer replaces `VAR` unless it is assigned again). `unset VAR[f]` removes the flag
  (and its `??=` default, but only if the flag itself was set).
- **Names with `${...}`** (`FILES:${PN}-dev`) are stored as written. At the end of the recipe
  (`ast.finalize`, after deferred inherits, before anonymous python) `expandKeys` expands
  every such name, in sorted order, and renames the variable: its value replaces any value
  already under the expanded name, its append / prepend / remove lists are added to the
  target's, its other flags are dropped.
- **Expansion** (`expandWithRefs`): every `${NAME}` with `NAME` matching
  `[a-zA-Z0-9\-_+./~:]+` is replaced by the finalised value of `NAME` (overrides, appends,
  removes applied); undefined references stay as written. Then `${@...}`
  (`\$\{@(?:\{.*?\}|.)+?\}`) is evaluated as python, and the whole pass repeats until the text
  stops changing (so `${${A}}` works). References inside `${@...}` are substituted before the
  python runs. A variable referencing itself is an error; deeper cycles end in a recursion
  error. sous-chef evaluates only the pure helpers of "Inline python evaluated statically"
  below (x1, 2026-11-18); any other python is left as text and the value is flagged
  `unevaluated_python`. A reference that closes a cycle is left in place and listed in
  `unresolved`.
- Legacy `_` override names: any name containing `_append`, `_prepend` or `_remove` is fatal;
  others (`RDEPENDS_${PN}`) are just different variables. sous-chef records them in the
  history (status `InactiveOverride`) and does not apply them.

`OVERRIDES` itself is defined in `conf/bitbake.conf`. In OE-Core it is, in shape:

```
${TARGET_OS}:${TRANSLATED_TARGET_ARCH}:pn-${PN}:layer-${FILE_LAYERNAME}:${MACHINEOVERRIDES}:${DISTROOVERRIDES}:${CLASSOVERRIDE}${LIBCOVERRIDE}:forcevariable
```

Do not hard-code this. Read it from the indexed `bitbake.conf` and expand it. Notable
entries: `pn-<recipe>` (per-recipe settings from conf files), `class-target` /
`class-native` / `class-nativesdk` via `CLASSOVERRIDE`, machine and SoC family names via
`MACHINEOVERRIDES`, `forcevariable` (highest).

**The two passes** (BitBake 2.18 `data_smart.py` `need_overrides`; the same loop in 2.0 and
2.8): each of the up to five iterations first sets `overrides = []`, computes `OVERRIDES`
with no override active, then computes it again with that result; equal ends the loop,
anything else runs the same two passes again and so ends in `bb.fatal("Overrides could
not be expanded into a stable state ...")`. So whenever BitBake gives a value at all,
`OVERRIDES` is the first pass. sous-chef computes both; when they differ it marks the
values that consult an override (`unresolved` gets `OVERRIDES`), except (x1) when the first
pass has entries it does not know and the second pass only knows fewer of them (python that
was evaluated in the first pass reads, in the second, a value whose override decisions
depend on those unknown entries): that is no sign of instability, and the first pass is
used.

### Inline python evaluated statically

Decided 2026-11-18 (overview.md, "Decisions"). `${@code}` is run by BitBake's
`VariableParse.python_sub` (BitBake 2.18 `lib/bb/data_smart.py`; the same in 2.0 and 2.8):
code that still holds a `${VAR}` reference (`__expand_var_regexp__.findall(code)`) is
returned as it is, never run; otherwise `compile(code.strip(), ..., "eval")`, then
`utils.better_eval(codeobj, DataContext(d), {'d': d})`, and `str(result)` replaces the
text. A `SyntaxError` whose message is `EOL while scanning string literal` or starts with
`unterminated string literal` is swallowed by `expandWithRefs` for the **whole**
`__expand_python_regexp__.sub` of that pass (no expression of the text is replaced, and the
pass loop goes on while the variable substitution changes the text); any other exception
fails the expansion. `DataContext` resolves a bare name that is not a builtin and not in
the global context (`bb`, `oe`, `os`, functions defined in classes) to `d.getVar(name)`.

sous-chef (`src/eval/pyexpr.rs`, called by `src/eval/expand.rs` after each variable
substitution pass, so in BitBake's order and laziness: a value is evaluated when it is
expanded, against the final datastore for `=`, against the datastore of that moment for
`:=`) evaluates `code` only when all of this holds, and otherwise leaves the text and flags
the value exactly as before:

- `code` has no `${VAR}` reference left, and no expression of the same pass has an
  unterminated string (the swallowed `SyntaxError` above);
- `code` parses in this subset, and nothing else: string literals `'...'` / `"..."` with
  the escapes `\\ \' \" \n \t` (prefixes `r` and `f` only, no triple quote, no implicit
  concatenation);
  decimal integers; `True` / `False` / `None`; list displays `[a, b]`, tuples, `[x for x in y if z]` with one `for`, also as
  the only argument of a call; the name `d` (only
  as an argument, or as `d.getVar` / `d.getVarFlag` / `d.expand`); calls of the allowlisted
  helpers below and of `len`, `bool` and `int` (positional only, as in python; `int` of an
  integer, a boolean, or a string that is an optional sign and ASCII digits only: python's
  surrounding whitespace, `_` and non-ASCII digits are not reproduced, a base argument is
  rejected), with positional and keyword arguments bound as python binds
  them to the helper's signature; `a + b` (strings, lists); `a % b` with the conversions
  `%s`, `%d` (of an integer) and `%%` only, `b` a single value or a tuple (needed by OE-core's
  arm tune python, see "Corpus" below), also f-strings whose fields have no conversion or
  format; `a - b` (integers); `a if c else b`; `and` / `or` (returning an
  operand, as python does) / `not`; one `==`, `!=`, `in` or `not in` per comparison (no
  chain), and `<`, `<=`, `>`, `>=` between integers or booleans only (kirkstone / scarthgap
  `EXTENDPE`: `['','${PE}_'][int(d.getVar('PE') or 0) > 0]`); `-` before an integer literal; `x[i]` on a list by an integer (negative counted
  from the end) or a boolean (`['', 'x:'][cond]`); a slice `x[a:b]` (of those with a step only `x[::-1]`) of a list, tuple or
  string, its bounds integers, booleans or `None`, with python's clamping (`util-linux.inc`'s
  `'.'.join(d.getVar('PV').split('.')[0:2])`); the string methods `split()` /
  `split(sep)`, `strip()` / `strip(chars)`, `replace(old, new)`, `startswith(s)`,
  `endswith(s)` (a tuple too), `lower()` / `upper()` (ASCII text only), `sep.join(list or str)`,
  `lstrip`, `rstrip`, `rsplit`, `split(sep, n)`, `partition`, `rpartition`, `find`, `count`,
  `removeprefix`, `removesuffix`, `isdigit`, `'{}'.format(...)`; `str`, `any`, `all`, `list`,
  `sorted` (strings); `x is None`; `os.path.join`, `normpath`, `basename`, `dirname`, `isabs`
  (string operations only); `bb.data.inherits_class(klass, d)`; calls of functions the classes
  define ("Class functions interpreted" below).
  Rejected: any other name (`bb.parse`, `oe.types`, a bare variable name), attribute or method,
  `lambda`, dictionaries, any other step or comprehension, `%` with anything else, byte
  strings, any other `is`, an order comparison of anything but integers, other arithmetic;
- every value it reads is **certain**: `d.getVar('X')` of a value that holds python left
  unevaluated, an undefined `${VAR}`, an uncertain override decision, a variable anonymous
  python or a handler sets, or one a file reached through an uncertain reference sets,
  stops the evaluation, and the note says which variable (`X holds python that is not
  evaluated`); a `${VAR}` substituted into the code whose value is not certain does the
  same. `d.getVar` of an unset variable is `None` only when nothing may set it: not when
  anonymous python sets it by name, when an override variant or a conditional append of it
  is inactive only because `OVERRIDES` is not known, when an unexpanded variable name may be
  it, or when it is one BitBake takes from the environment by default (BitBake 2.18
  `lib/bb/utils.py` `preserved_envvars` / `preserved_envvars_exported`: `BBPATH`,
  `BB_PRESERVE_ENV`, `BB_ENV_PASSTHROUGH_ADDITIONS`, `BB_TASKHASH`, `HOME`, `LOGNAME`,
  `PATH`, `PWD`, `SHELL`, `USER`, `LC_ALL`, `BBSERVER`; the same lists in 2.0 and 2.8). A
  name the user passes through `BB_ENV_PASSTHROUGH_ADDITIONS` is not known statically: an
  unset variable is then read as `None`, the same gap every static value has;
- it is no cycle: `d.getVar` of a variable being expanded is left unevaluated (BitBake ends
  in a recursion error);
- python would not raise: an `AttributeError` (`d.getVar('X').split()` with `X` unset), an
  `IndexError`, a `ValueError` of `to_boolean`, a `TypeError` is never reproduced, the
  expression just stays unevaluated (BitBake would fail to expand the value).

`str()` of the result: a string as it is, `True` / `False`, `None`, an integer in decimal;
a list (python's `repr`) is not reproduced. Python's whitespace for `split()` / `strip()`
is `char::is_whitespace` plus U+001C..U+001F (`Py_UNICODE_ISSPACE`).

The helpers, each from its source; the BitBake functions are the same code in 2.0
(Kirkstone), 2.8 (Scarthgap) and 2.18 (Wrynose) apart from `filter`, which 2.18 moved into
`filter_string`; the OE-core ones are the same on `origin/kirkstone`, `origin/scarthgap` and
Wrynose `33a6bd6cc8` unless said:

| Helper | Source | Semantics reproduced |
|---|---|---|
| `bb.utils.contains(variable, checkvalues, truevalue, falsevalue, d)` | `lib/bb/utils.py` `contains` | `val = d.getVar(variable)`; falsy (unset or empty): `falsevalue`; `checkvalues` split on whitespace when a string, else `set(checkvalues)`; `truevalue` when it is a subset of `set(val.split())` (an empty set is), else `falsevalue`. The values are returned as given (`True` gives `"True"`). |
| `bb.utils.contains_any(...)` | `contains_any` | the same, `truevalue` when the intersection is not empty (never for empty `checkvalues`). |
| `bb.utils.filter(variable, checkvalues, d)` | `filter` / `filter_string` (2.18) | falsy value: `''`; else `' '.join(sorted(checkvalues & set(val.split())))`. |
| `bb.utils.to_boolean(string, default=None)` | `to_boolean` | falsy: `default`; an integer (a boolean too): `!= 0`; `lower()` in `y yes 1 true` / `n no 0 false`, else `ValueError` (not evaluated). Non-ASCII text is not evaluated. |
| `bb.utils.vercmp_string(a, b)` | `vercmp_string`, `split_version`, `vercmp`, `vercmp_part`, `explode_version` | `strip(" <>=")`; epoch `int()` of the part before the first `:` (then the second part only), revision after the last `-`; parts: digit runs `(0, int)`, letter runs `(1, str)`, `~` `(-1)`, any other character `(2, c)`; an exhausted side is `(0, None)`, which loses to anything. Returns the epoch difference, else -1 / 0 / 1. Text with non-ASCII or control characters is not evaluated. |
| `oe.utils.conditional(variable, checkvalue, truevalue, falsevalue, d)` | `lib/oe/utils.py` `conditional` | `d.getVar(variable) == checkvalue` (`None` equals no string). |
| `oe.utils.ifelse(condition, iftrue=True, iffalse=False)` | `ifelse` | python truth of `condition`. |
| `oe.utils.vartrue(var, iftrue, iffalse, d)` | `vartrue`, `lib/oe/types.py` `boolean` | `boolean(d.getVar(var))`: `None` false; `lower()` in `yes y true t 1` / `no n false f 0`, else `ValueError` (not evaluated). |
| `oe.utils.less_or_equal(variable, checkvalue, truevalue, falsevalue, d)` | `less_or_equal` | `float(d.getVar(variable)) <= float(checkvalue)`; only plain decimals (`12`, `1.5`) and integers are evaluated (python's `float` also takes spaces, `1e3`, `inf`, `1_0`). |
| `oe.utils.version_less_or_equal(...)` | `version_less_or_equal` | `bb.utils.vercmp_string(d.getVar(variable), checkvalue) <= 0`. |
| `oe.utils.both_contain(variable1, variable2, checkvalue, d)` | `both_contain` | both values must be set (`None.split()` raises); `checkvalue` a subset of both: `" ".join(checkvalue)` (a python `set`: evaluated only for zero or one word, since the order of several is python's hash order), else `""`. |
| `oe.utils.prune_suffix(var, suffixes, d)` | `prune_suffix` | each non-empty suffix in order, cut when `var` ends with it; then `MLPREFIX` cut from the front when set and `var` starts with it. |
| `oe.utils.all_distro_features(d, features, truevalue="1", falsevalue="")` / `any_distro_features(...)` | `all_distro_features` / `any_distro_features` | `bb.utils.contains` / `contains_any` on `DISTRO_FEATURES`. |
| `oe.utils.filter_default_features(varname, d)`, `oe.utils.set_difference(variable1, variable2, d)` | `filter_default_features`, `set_difference` (Wrynose only: neither function is on `origin/scarthgap` or `origin/kirkstone`) | `set_difference(varname + "_DEFAULTS", varname + "_OPTED_OUT")`: first value falsy: `""`; second falsy: the first value as it is; `*` among the second's words: `""`; else `" ".join(sorted(set(v1.split()) - set(v2.split())))`. Not on the requested allowlist; added because OE-core Wrynose's `bitbake.conf` appends it to `DISTRO_FEATURES` and `MACHINE_FEATURES`, which the skip checks read. A call on an older release, where the function does not exist, fails in BitBake; sous-chef does not check the release here. |
| `oe.utils.class_filter_features(defaults, features_var, filter_var, d)` | `class_filter_features` (Wrynose only: not on `origin/scarthgap` or `origin/kirkstone`) | `set(d.getVar(features_var).split())` (unset raises) united with `bb.utils.filter_string(defaults, d.getVar(filter_var))` (`''` for empty `defaults`; else the sorted words of `defaults` in the filter value, whose `set(None)` raises), joined sorted. Written by `set_class_filter` ("Class-extension read filters"). |
| `d.getVar(name)`, `d.getVar(name, True)`, `d.getVar(name, expand=...)` | `data_smart.py` `getVar` | the finalised, expanded value (overrides, appends, removes), `None` when unset; `expand` false is not evaluated (the unexpanded value is not reproduced), nor are `noweakdefault` / `parsing`. |
| `d.getVarFlag(name, flag)` | `getVarFlag` | the expanded flag (a `??=` flag default when unset), `None`; `expand` false and flags starting with `_` are not evaluated. |
| `d.expand(text)` | `expand` | the text expanded against the datastore (no owner, so no self-reference check). |

#### Class functions evaluated statically (acc-helpers)

BitBake runs a top-level `def` when it parses it (`ast.PythonMethodNode.eval`:
`bb.methodpool.insert_method` executes the text into the one global python context
`bb.utils._context`; the text is also stored as the variable, flags `func`, `python`), so a
call resolves to the definition of that name executed **last**, and a layer can redefine a
class function (OE-core's own `gcr` and `libgudev` recipes redefine `gnome_verdir`; meta-gnome
recipes too). `bb.data.inherits_class(klass, d)` (BitBake 2.18 `lib/bb/data.py`, the same in
2.0 and 2.8): any path in `__inherit_cache` ending with `/<klass>.bbclass`;
`oe.utils.inherits(d, *classes)` is `any(inherits_class(c, d) ...)` (the same on kirkstone,
scarthgap, Wrynose).

sous-chef (`src/eval/classfn.rs`, called from `pyexpr.rs`): for each allowlisted name the
replay records the last `def` of it the parse executed (`ReplayNotes::class_defs`) and
whether its text, read back from the file (trailing blank lines and `\r` aside), is the
verified one; a call is evaluated only then, with the semantics below and the reads in
python's order (so a read that is not certain stops only where python needs it). Any other
definition is interpreted (next section); with none the expression stays unevaluated and the
note says so ("... is not defined in this parse"). `inherits_class` is answered from the replay's `__inherit_cache` only when no
reference that could inherit a class (an `inherit`, `inherit_defer`, `INHERIT` word, or an
`include` / `require` outside a `.conf`) was left unfollowed for python or undefined
variables, or followed with an uncertain value; otherwise the call stops as uncertain. The
value a function returns is substituted and expanded again in the next pass, as in
BitBake (`get_base_dep` returns the text `${BASE_DEFAULT_DEPS}`).

| Function | Source (OE-core) | Releases with the verified text | Semantics reproduced; why pure |
|---|---|---|---|
| `base_set_filespath(path, d)` | `classes-global/utils.bbclass` (`classes/` on kirkstone) | kirkstone, scarthgap, Wrynose | `path` must be a list of strings (a string would be iterated by character in python; not reproduced). `FILESEXTRAPATHS` (unset: `""`) with `__default:` removed, split on `:` and put before `path` when not empty; `(":" + FILESOVERRIDES).split(":")` reversed; for each override, each non-empty path element, `os.path.join(p, o)` (posix: `o` when absolute, else `p` + `/` unless `p` ends with `/`, + `o`); joined with `:`. Reads two variables, string operations only. |
| `get_autotools_dep(d)` | `classes-recipe/autotools.bbclass` | kirkstone, scarthgap, Wrynose | `INHIBIT_AUTOTOOLS_DEPS` truthy: `''`; `PN` (unset: python raises); `autoconf-native` / `automake-native`: `''`; else `autoconf-native automake-native `, then unless `PN` is `libtool` / `libtool-native` or ends with `libtool-cross`: `libtool-native `, and `libtool-cross ` unless it inherits `native`, `nativesdk` or `cross` or `INHIBIT_DEFAULT_DEPS` is truthy (in that order, short-circuit). Reads variables and `__inherit_cache` only. |
| `get_base_dep(d)` | `classes-global/base.bbclass` | kirkstone, scarthgap, Wrynose | `d.getVar('INHIBIT_DEFAULT_DEPS', False)` (unexpanded) truthy: `""`, else the text `${BASE_DEFAULT_DEPS}`. Decided from the expanded value: unset means the unexpanded one is unset, non-empty means it is non-empty (expansion and `:remove` act only on a value that is there); an empty expanded value is not evaluated. |
| `gettext_dependencies(d)` | `classes-recipe/gettext.bbclass` | kirkstone, scarthgap, Wrynose | `INHIBIT_DEFAULT_DEPS` truthy and not `inherits(d, 'cross-canadian')`: `""`; `USE_NLS == 'no'`: `gettext-minimal-native`; else `gettext-native`. |
| `gettext_oeconf(d)` | `classes-recipe/gettext.bbclass` | kirkstone, scarthgap, Wrynose | `USE_NLS == 'no'`: `--disable-nls`; `INHIBIT_DEFAULT_DEPS` truthy and not cross-canadian: `--disable-nls`; else `--enable-nls`. |
| `gnome_verdir(v)` | `classes-recipe/gnomebase.bbclass` | kirkstone, scarthgap, Wrynose | `".".join(v.split(".")[:-1]) or v` on a string. The recipes' own redefinitions (`gcr`: `[:2]`; `libgudev`: `return v`) are other texts: interpreted. |
| `map_kernel_arch(a, d)` | `classes-recipe/kernel-arch.bbclass` | scarthgap, Wrynose (kirkstone's has no `loongarch` line: another text) | `valid_archs` read first (unset raises); the `re.match` patterns in order, reproduced as string tests (anchored at the start, `$` at the end; an `a` holding a newline is not evaluated): `(i.86\|athlon\|x86.64)$` `x86`, `arceb$` `arc`, `armeb$` `arm`, the four `aarch64` forms `arm64`, `loongarch(32\|64\|)$` `loongarch`, `mips(isa\|)(32\|64\|)(r6\|)(el\|)$` `mips`, prefix `mcf` `m68k`, `riscv(32\|64\|)(eb\|)$` `riscv`, prefix `ppc` / `powerpc` `powerpc`, `sh(3\|4)$` `sh`, prefix `bfin` `blackfin`, prefix `microblazeeb` / `microblazeel` `microblaze`, a word of `valid_archs` itself; else `a` when `TARGET_OS` does not start with `linux`, and otherwise the function calls `bb.error` and returns `None`: not evaluated. |
| `map_uboot_arch(a, d)` | `classes-recipe/kernel-arch.bbclass` | kirkstone, scarthgap, Wrynose | prefix `ppc` / `powerpc`: `ppc`; `i.86$`: `x86`; else `a`. |

Checked: every expected value in `pyexpr.rs`'s tests (`class_functions`,
`kernel_arch_mappings`) is what the verified definition returns when python 3 executes it
with a datastore stub; `tests/eval_classfn.rs` runs them through the replay with the
definitions copied into `tests/fixtures/classfn/realdefs.bbclass`. Rejected: busybox's
`features_to_busybox_conf` / `_del` (recipe code, `busybox.inc`; pure, but built on a nested
helper mutating lists: not added), functions reading the host or files (as listed below).

#### Class functions interpreted

Every other function the classes define is run from **the text of the definition in force**
(`src/eval/pydef.rs`): the last `def` of the name the parse executed, read from the file it
is in. No function is known by name and nothing is copied from OE-core, so a layer that brings
its own version of a class gets the values its version gives.

- **Statements**: assignment to a name, a tuple of names or a list item; `+=`;
  `x.append(v)`, `x.extend(v)`; `if` / `elif` / `else`; `for` (no `else`) with `break` and
  `continue`; `return`, `pass`, docstrings, comments, `import` of `re`, `os`, `bb`, `oe`.
  Expressions are those above plus the function's local names and `re.sub(pattern, repl, s)` for
  ASCII text and patterns that python and Rust's `regex` read alike. Anything else (`try`,
  `while`, `with`, `raise`, `lambda`, a nested `def`, `open`) stops the evaluation only when it
  is reached: a `raise` for an unknown architecture does no harm for a known one. `global` and
  `yield` refuse the whole function.
- **Lists**: values are copies here, references in python. A list changed in place while
  another name, list, call or loop may hold the same one is not evaluated.
- **Bounds**: 12 nested calls, 50,000 steps per evaluation, 1 MiB per value.
- **Which definition**: not certain, so not evaluated, when a file that was not read, or was
  read through an uncertain value, could define the name again. A `.conf` file cannot.
- What the function reads must be certain, as above. When it stops, the value is flagged and
  the note names the construct and the function (``  `try` in pypi_package()``).

Checked against CPython: `tests/fixtures/pyexpr/defs.py` (made-up functions for every statement,
and for what must be refused) is part of the oracle below. `live_defs` of
`tests/pyexpr_oracle.rs` with `tests/fixtures/pyexpr/defs_check.py` calls every class function of
whole layers with many values and lets python repeat those that were evaluated: of the 459
functions of OE-core and meta-openembedded (Wrynose) 119 give a value for some input, 31,375
calls, none different (2026-12-16). The rest mostly read files, run programs or write variables.

Not evaluated: `oe.utils.set_intersect` (it returns `" ".join(val1 & val2)`, a set of
several strings in python's hash order: COMBINED_FEATURES stays flagged), and every other
function. Those that read the host or the filesystem must never be evaluated statically:
`os.uname()` (`BUILD_ARCH`, `BUILD_OS`: only `os.uname()[4]` and `os.uname()[0].lower()`,
and only from `sous-chef.toml [build_host]` or an earlier build's log, never from the host
sous-chef runs on, see "The build host from `sous-chef.toml`"), `oe.utils.cpu_count()` (`PARALLEL_MAKE`,
`BB_NUMBER_THREADS`), `os.getpid()`, `time.strftime(...)`, `bb.utils.which(...)` (searches
`PATH` on disk), `oe.utils.read_file(...)`, `get_perl_version(d)` and the other functions
that open files of the sysroot or the kernel build directory, `bb.fetch.get_checksum_file_list`,
`oe.utils.get_host_gcc_version`. Functions a class defines with `def`
(`meson_array`, `systemd_filter_services`, `all_multilib_tune_values`, ...) are metadata
code: interpreted as far as "Class functions interpreted" goes. `bb.parse.vars_from_file` (`PN`, `PV` from the
file name) is computed by the replay itself ("Replay").

**Corpus** (the `${@...}` of OE-core, meta-arm and meta-kiss* in the live workspace, lines
joined at `\`, comments left out; `tests/pyexpr_oracle.rs` `live_corpus`): 2156 expressions;
1691 parse in the subset. By the functions they call (an expression counts once per
function): `bb.utils.contains` 1300, `d.getVar` 280, `bb.utils.filter` 130,
`bb.utils.contains_any` 46, `oe.utils.conditional` 32, `oe.utils.vartrue` 13,
`bb.utils.to_boolean` 4, `d.getVarFlag` 5, `d.expand` 4, `oe.utils.filter_default_features`
2, `oe.utils.ifelse` 2, `oe.utils.prune_suffix` 1, `oe.utils.set_intersect` 1; none calls
`less_or_equal`, `version_less_or_equal`, `both_contain`, `all_distro_features`,
`any_distro_features` or `vercmp_string` (implemented from the source all the same). The
most common calls outside the allowlist: `meson_array` 31, `os.path.relpath` 28,
`get_perl_version` 14, `systemd_filter_services` 13, `all_multilib_tune_values` 12,
`oe.utils.parallel_make_argument` 8, `oecmake_map_compiler` 8, `oe.utils.trim_version` 7,
`get_compiler_rt_arch` 6, `oe.utils.cpu_count` 5, `oe.utils.parallel_make` 5,
`oe.tune.riscv_isa_to_tune` 5. `%` occurs in 28 expressions; it is in the subset because
the arm tune's `TUNE_PKGARCH` (`('-%s' % d.getVar('TUNE_CCARGS_MFPU').split()[-1]...)`)
decides `PACKAGE_ARCH` and so every target recipe's `WORKDIR`, `S`, `B`, `T` and the
`CFLAGS` that hold them; `bool()` likewise for `MACHINE_ARCH` (`bitbake.conf`:
`[d.getVar('TUNE_PKGARCH'), d.getVar('MACHINE')][bool(d.getVar('MACHINE'))]`), the
`PACKAGE_ARCH` of machine-specific recipes (kernel, boot loader, images).

**Checked against the real helpers**: `tests/fixtures/pyexpr/oracle.tsv`, written by
`tests/fixtures/pyexpr/oracle.py` with BitBake 2.18's `lib/bb` and OE-core Wrynose's
`meta/lib` imported, runs some 360 expressions over 114 pairs of values (unset, empty, spaces and
tabs, `Yes`, `0`, versions, ...): of the 36,563 cases where python succeeds sous-chef
evaluates 32,574 with the same `str()` and leaves the rest; where python raises (4,705)
sous-chef never evaluates (`tests/pyexpr_oracle.rs`).

**Where it takes effect**: everything that expands a value: `var`, the `recipe` views,
`deps`, names with `${@...}` (`expandKeys`), `include` / `require` / `inherit` /
`inherit_defer` arguments, `OVERRIDES` (OE-core's `DISTROOVERRIDES ?= "${@d.getVar('DISTRO')
or ''}"`, `TRANSLATED_TARGET_ARCH ??= "${@d.getVar('TARGET_ARCH').replace("_", "-")}"`,
`soc-family.inc`'s `['', '${SOC_FAMILY}:']['${SOC_FAMILY}' != '']` and the
`arch-*.inc` `bb.utils.contains('TUNE_FEATURES', ...)` of `MACHINEOVERRIDES`; `TARGET_OS`
is plain text with `${LIBCEXTENSION}${ABIEXTENSION}`, whose `['', '-gnu'][...]` is in the
subset), `DISTRO_FEATURES` / `MACHINE_FEATURES` (`filter_default_features`; not
`COMBINED_FEATURES`, `set_intersect`), `PACKAGECONFIG`, `SRC_URI`, and so the skip checks.
Anonymous python and python functions are never run. A value produced with an evaluated
expression is not flagged; `DataStore::python_log` lists what was evaluated and what was not
(with the reason), and `var`, `overrides` and `deps` say it in one note line.

Anonymous python that writes through a function it defines (OE-core `base.bbclass`:
`def appendVar(varname, appends): ... d.appendVar(varname, ...)`, called as
`appendVar('PACKAGECONFIG_CONFARGS', extraconf)`, `appendVar('DEPENDS', ...)`,
`appendVar('RDEPENDS:${PN}', ...)`) is taken to set those names (the full expanded name
for one with an override part): with python evaluated, `EXTRA_OECONF` (which appends
`${PACKAGECONFIG_CONFARGS}`) was otherwise unflagged and short of the options BitBake
adds.

### When a value is flagged

Checked in BitBake 2.18.0 (`lib/bb/data_smart.py`, `lib/bb/parse/ast.py`) for the
over-flagging round (`acc-overflag`). A value carries `unevaluated_python` or `unresolved`
only for something that can still change it; what follows **cannot**, and does not flag
(tests: `tests/eval_anon_writes.rs`, `python_that_cannot_reach_the_value_does_not_flag_it`):

- **python in an assignment a later `=` replaces**: `DataNode.eval` stores the new text
  with `setVar(key, val, parsing=True)`, which replaces `_content`; `${@...}` is run only
  when a value is expanded (`expandWithRefs`), so the replaced text is never run. The
  exception is `:=`, expanded at once (`e.expand(groupd["value"], ...)`): its python runs
  even when replaced later; a side effect of inline python (a `d.setVar` inside `${@...}`)
  is not modelled anywhere (see "What the static evaluator cannot do").
- **a `?=` that does not apply** (`getFunc` is `getVar(key, False, noweakdefault=True,
  parsing=True)`; the value is used only when that is `None`), and **a `??=` default**
  under a set value (stored as `_defaultval`, read only when there is no `_content`).
- **an override variant or conditional `:append` / `:prepend` / `:remove` whose override
  is not active**, when `OVERRIDES` is known (`getVarFlag` keeps only active variants).
  When `OVERRIDES` has entries that are not known statically, any decision on an inactive
  variant may be wrong: flagged, with the cause "which override variant ... depends on
  OVERRIDES entries that are not known statically (`<entry>`)". On yocto-kiss this is
  every native and nativesdk target (`BUILD_ARCH` is `os.uname()`) unless
  `[build_host]` or a build's log gives it.
- **python in a flag only** (`X[doc] = "${@...}"`): flags are not `_content`.

What does flag: python left in the text (own or of a referenced value); a `:remove` whose
text holds python (it can remove any word); an undefined variable; a referenced value that
is flagged; a name anonymous python writes (below).

`DataStore::flag_causes(name)` names each cause at the variable that carries it, with the
references that lead there (`anonymous python at meta:classes-global/base.bbclass:454-737
may write PACKAGE_ARCH, used via UNPACKDIR > WORKDIR > MULTIMACH_TARGET_SYS`); `var` prints
the first three as `note: uncertain: ...` lines (a write by name of the variable itself has
its own warning and is not repeated).

### Anonymous python writes that cannot happen

`ast.MethodNode.eval` turns `python () { <body> }` into `def __anon_<line>_<file>(d):` +
the body (`bb.methodpool.insert_method`) and appends the name to `__BBANONFUNCS`;
`ast.finalize` runs them after `expandKeys` and the `RecipePostKeyExpansion` handlers,
before `RecipeTaskPreProcess` and `handleVirtRecipeProviders`, as
`runAnonFuncs`: `funcname(d)` for each, in order. So a `return` ends that function only,
and a write under a condition that is false does not happen. `eval::anon` (since
`acc-overflag`) decides such conditions after finalisation and takes a name out of
`python_vars` when **every** write to it, from every function, is proved not to happen
(listed in `ReplayNotes::no_writes`, with the reason per function; `var` says
`note: anonymous python at <loc> does not write <name> here: <reason>`):

- **An early return**: the function's first statements (after comments, blank lines and
  `import` lines) are `if <cond>:` / `return` (or `if <cond>: return`), `<cond>` in the
  subset of "Inline python evaluated statically" and true here. The function writes
  nothing, whatever names it writes or how (`AnonPython::returns_early`). OE-core
  `multilib_script.bbclass`: `if not d.getVar("MULTILIB_VARIANTS"): return`, then
  `d.appendVar("FILES:" + pkg, ...)` (which flags every `FILES:*`).
- **Writes under `if` / `elif`**: every literal `d.<write>('NAME', ...)` call of the name
  starts its own line and sits inside an `if <cond>:` or `elif <cond>:` (the statements
  found by indentation above it), and for each call one of those conditions is false
  here (`if bb.utils.contains('DISTRO_FEATURES', 'x', True, False, d):`). An `elif` body
  runs only when its own condition is true. Not used: `else`, a call on the line of its
  `if`, a call in a nested `def`, a line above it with less indentation that is not a
  block header (a continued statement), a body with a tab or a triple-quoted string, or
  one that rebinds `d`, `bb` or `oe`.
- **OE-core `base.bbclass`, recognised line for line** (indentation included; any other
  text keeps the writes possible). Wrynose `33a6bd6c` line numbers:
  - *PACKAGECONFIG* (471-549; the same lines in Scarthgap and Kirkstone except the
    wrapper's `DEPENDS` / `RRECOMMENDS` test, not used here): the local
    `appendVar(varname, appends)` returns at once on an empty list; the lists are built
    from `d.getVarFlags("PACKAGECONFIG")`, which (`data_smart.getVarFlags`, `expand=False`,
    `internalflags=False`) returns every flag but names starting with `_` or `:`, a
    `_defaultval_flag_X` as `X` when `X` has no value, unexpanded. Per flag,
    `items = flagval.split(",")`; a flag in `PACKAGECONFIG` adds item 0 to
    `PACKAGECONFIG_CONFARGS`, 2 to `DEPENDS`, 3 to `RDEPENDS:${PN}`, 4 to
    `RRECOMMENDS:${PN}` when not empty; a flag not in it adds item 1 to
    `PACKAGECONFIG_CONFARGS`. When no flag gives a list an item, that name is not written.
    Note that **every** flag counts, `doc` too: a `PACKAGECONFIG[doc]` with a comma adds its
    text after the comma to `PACKAGECONFIG_CONFARGS` in BitBake. Only when nothing python or
    an uncertain file may have set a flag; a flag `export` / `unexport` (an integer in
    BitBake, `flagval.split` fails) keeps it possible.
  - *hg fetcher* (623-642): `d.appendVar("EXTRANATIVEPATH", ' python3-native ')` for a
    `SRC_URI` entry with `uri.scheme == "hg"`; `bb.fetch2.URI.__init__` takes the scheme
    from `urllib.parse.urlparse` (lower-cased) of the text before `;`. No entry containing
    `hg:` in any case: not written.
  - *multimachine* (694-736, identical in Scarthgap and Kirkstone):
    `d.setVar('PACKAGE_ARCH', "${MACHINE_ARCH}")` only after
    `if (pkg_arch == mach_arch): return`, and only when (a) a `file://` entry of `SRC_URI`
    is found in a `FILESPATH` entry whose `os.path.basename` is `MACHINE` and which
    `os.path.isdir`, unless `SRC_URI_OVERRIDES_PACKAGE_ARCH` is `'0'`, or (b) some
    `PACKAGE_ARCH_<pkg>` for a word of `PACKAGES` is non-empty and equals `MACHINE_ARCH`.
    Not written when `PACKAGE_ARCH` already equals `MACHINE_ARCH` (both certain), or when
    (a) is impossible (`SRC_URI_OVERRIDES_PACKAGE_ARCH` is `0`, or `SRC_URI` has no
    `file://` word, or `FILESPATH` is certain and none of its absolute entries named after
    `MACHINE` is a directory, an overlay file counting) and (b) is (no variable named
    `PACKAGE_ARCH_*` anywhere, or none equal to `MACHINE_ARCH`). The opaque calls of the
    function (`set_packagetriplet(d)`, `oe.license.*`, the fetcher) write no variable this
    reads (`set_packagetriplet`: `PKGTRIPLETS`, `PKGMLTRIPLETS`; `lib/oe/license.py` has no
    write).

Every condition is decided from **certain** values only (no python, no undefined variable,
no uncertain override decision, not in `python_vars`, an unset variable nothing may set):
`DataStore::python_value`. While one name's writes are decided it is taken out of
`python_vars`, which is sound: if some write to it happened, the first one would have read
the static value (no earlier write), and every other value its condition read was certain,
hence written by no anonymous python; the condition was then false. Names an event handler
or a filter put in `python_vars` (`ReplayNotes::fixed_python_vars`) are never taken out.
A function that writes through names that cannot be read gets a warning in the tools ("What a
function hides", below) but does not flag other values. Since acc-unfollowed the proof is not
used for a name a **computed-name value write** may reach: `d.setVar` / `appendVar` /
`prependVar` / `delVar` / `renameVar` / `setVarFilter` whose first argument is not a string
literal, in a function not proved to return at once, keeps every name possible, unless the
argument is a local whose every assignment starts with a string literal (`task =
"do_image_%s" % t`: only names starting `do_image_`) or the first parameter of a local
`def` whose every call passes a literal (`base.bbclass`'s `appendVar(varname, ...)`).
Flag writes (`setVarFlag(task, ...)`) change no value. On the three differentials the
computed-name value writes are `image.bbclass`'s `d.setVar(task, ...)` (`do_image_*`) and
`base.bbclass`'s wrapper; nothing anon.rs takes out is reached, and no count changed.

### What a function hides

`eval/unseen.rs` finds, for each anonymous function, the **values** it may set under a name its
text does not give (`AnonPython::unseen`): it follows the datastore `d` through the body.

- `d.setVar` / `appendVar` / `prependVar` / `delVar` / `renameVar` / `setVarFilter`: a literal
  first argument is a write by name. `'FILES:' + p`, `"do_image_%s" % t` or a local assigned
  such a text gives the start of the name. Anything else may be any name.
- `d.setVarFlag` and the other flag writes change no value (`data_smart.py` keeps the flags of a
  name beside its value), unless the flag is a part of the value (`_defaultval`, `:append`).
- A call that is given `d` is followed: a `def` of the metadata (the one in force), a function
  of a layer's `lib/<module>.py` (of every layer that has it), one defined in the body. The names
  they set by a literal count as writes of the function, and flag the value.
- Of BitBake's own functions only these are taken to set no value of the metadata:
  `bb.utils.contains`, `contains_any`, `filter`; `bb.data.inherits_class`, `createCopy`, `expand`;
  `bb.build.addtask`, `deltask`, `tasksbetween`, `preceedtask`, `listtasks`;
  `bb.parse.mark_dependency`. `bb.fetch2.Fetch(...)` may set `SRCREV_<name>` (`fetch2/gomod.py`).
- `siteinfo.bbclass` runs the functions `SITEINFO_EXTRA_DATAFUNCS` names (a BSP layer's hook):
  they are followed when its value is certain.
- Every other use of `d` (stored, given to code that is not found, `exec`) may set any name.

Checked by `tests/unseen_live.rs` on every variable of the `bitbake -e` output of the survey's 362
recipes (732,411 values, OE-core and meta-openembedded on Wrynose): no value that differs because
of python is without a flag or a warning. 348 of the recipes have no write that may be any name;
before, each had 6 to 14 functions under the warning. No other value differs without a flag, a
warning or a note either (the next section).

### What BitBake itself puts in the datastore

Three values were wrong without a flag because no statement of the layers shows them
(BitBake 2.18.0):

- **From the environment** (`lib/bb/data.py` `inheritFromOS`, before any file is read): the
  variables of `preserved_envvars`. A `?=` or `??=` does not apply when the environment has the
  variable, so with no `=` or `:=` of it the value is uncertain, and so is what is built from it:
  `SHELL ?= "bash"` (`terminal.bbclass`), `DEVSHELL = "${SHELL}"`. `BBPATH` is reproduced.
- **`BBINCLUDED`** (`lib/bb/cookerdata.py`, `lib/bb/parse/ast.py` `finalize`): the paths of all
  files read or looked for, set when the configuration is parsed and again when a recipe is
  finalised. `HOSTTOOLS` asks whether `testimage.bbclass` or `testsdk.bbclass` is in it.
  sous-chef does not know the whole text (the files looked for in vain are in it too), but
  answers `"<name>.bbclass" in d.getVar("BBINCLUDED")` from the files it read
  (`DataStore::included_certain`), when no class reference is in doubt: while a recipe is
  parsed (`:=`), from the configuration's files only, as BitBake does.
  Every other use stays uncertain.
- **`BB_HASHSERVE`** (`lib/bb/cooker.py` `handlePRServ`): `auto` becomes the address of the
  server BitBake starts, `unix://${TOPDIR}/hashserve.sock`. The value stays `auto`, with a note.

### Anonymous python reproduced exactly (acc-anon-models)

A few OE-core anonymous functions are not left unrun: their writes are reproduced
(`eval::anonmodel`, `Replay::apply_anon_models`). Confirmed in BitBake 2.18.0 (yocto-kiss
`6e260eb6ab`), 2.8.1 and 2.0.0 (`lib/bb/data_smart.py`, `lib/bb/parse/ast.py`, the same code
on all three):

- **When and in which order.** `ast.finalize` runs `runAnonFuncs(d)`: one
  `better_exec` of `"<name>(d)"` for each name of `__BBANONFUNCS`, in parse order, after
  `expandKeys` and the `RecipePostKeyExpansion` handlers and before `handleVirtRecipeProviders`.
  A function reads the datastore as the functions before it left it; a later one cannot
  change what it read.
- **What a write stores.** `appendVar(var, value)` is `setVar(var + ":append", value,
  ignore=True, parsing=True)` and `prependVar` the `:prepend` form: an entry of the
  `:append` list like a `VAR:append = "..."` statement, so the text is joined without a
  space and a `:remove` still applies when the value is read. `setVar(var, value)` from
  anonymous python has no `parsing` in its `loginfo`, so it deletes `var`'s `:append`,
  `:prepend` and `:remove` lists, deletes (`delVar`) every override variant of `var` whose
  override is active, and drops `var` from `overridedata`, then stores the value
  (`DataStore::rewrite`, which since acc-anon-models also deletes the active variants when
  `OVERRIDES` is known). `setVar` of a name holding `${...}` stores that name literally
  (`expandKeys` has already run): `python3`'s `d.setVar('ALLOW_EMPTY:${PN}-modules', '1')`
  writes a variable no `getVar('ALLOW_EMPTY:python3-modules')` reads.
- **A `def` the function calls.** BitBake executes a top-level `def` when it parses it
  (`bb.methodpool.insert_method`), into one global context, so the definition in force at
  `runAnonFuncs` is the last one parsed. A `def` writes what its body writes:
  `update-alternatives.bbclass`'s `ua_extend_depends(d)` appends to `DEPENDS`, the glib
  recipe's `find_meson_cross_files(d)` to `EXTRA_OEMESON`. Since acc-anon-models the replay
  adds the literal writes of every `def` an anonymous function calls (directly or through
  other `def`s, the last definition of each name) to that function's writes
  (`Replay::def_call_writes`), so those values are flagged; before, the `glib-2.0`
  `EXTRA_OEMESON` of Scarthgap and Kirkstone was unflagged and short of the
  `--cross-file` words once `PACKAGECONFIG_CONFARGS` became certain.

**Which functions, and what they compute.** A model applies only when the function's
text is byte for byte one of the verified texts in `src/eval/anonmodel/` (copied from
OE-core Wrynose `33a6bd6cc8`, Scarthgap `fc4316861b`, Kirkstone `9687b9409d`; `\r` and
trailing blank lines aside), and the `def`s it calls are the verified texts too. Every
input must be certain on a copy of the datastore where only names an *earlier* function
that is not modelled may write count as written by python; a function that would raise,
`bb.error` or `bb.fatal` is not modelled. Otherwise its writes stay flagged and
`DataStore::flag_causes` says why (`its verified text is modelled, but not here: <why>`).

| Function | Texts | Reproduced | Inputs that must be certain |
|---|---|---|---|
| `base.bbclass` `python ()`: the `PACKAGECONFIG` block | 3 (Wrynose; Scarthgap; Kirkstone; the block is the same in Scarthgap and Kirkstone) | `appendVar('DEPENDS' / 'RDEPENDS:${PN}' / 'RRECOMMENDS:${PN}' / 'PACKAGECONFIG_CONFARGS', ...)` through the local wrapper, as described under "Anonymous python writes that cannot happen", plus the wrapper's `expandFilter`: for a name containing `DEPENDS` (Wrynose: or starting with `RRECOMMENDS`) the words of `d.expand(" ".join(appends))` without `(...)` versions (`bb.utils.explode_deps`) get the `nativesdk-` prefix when the recipe inherits `nativesdk` or `cross-canadian`, the `-native` suffix when it inherits `native` (Wrynose: or `cross`), else the `MLPREFIX` prefix when that is not empty; `-native` words and words containing `-cross-` are kept, `virtual/x` becomes `virtual/<prefix>x<ext>`. Refused: more than six fields (`bb.error`), an invalid or active conflict (`bb.error` / `bb.fatal`), a flag `export` / `unexport`, a `??=` flag | `PACKAGECONFIG` and its flags (no anonymous python, uncertain file or reference effect may write them), and, when a list is not empty, the inherits above and `MLPREFIX`, `PN` |
| `cmake.bbclass` `python()` | 1 | `OECMAKE_GENERATOR` containing `Unix Makefiles`: `OECMAKE_GENERATOR_ARGS = "-G '<g>' -DCMAKE_MAKE_PROGRAM=<MAKE>"`, `do_compile[progress] = "percent"`; containing `Ninja`: `DEPENDS:append " ninja-native"`, the `ninja` args, `do_compile[progress] = "outof:^\[(\d+)/(\d+)\]\s+"`; else `bb.fatal` (refused) | `OECMAKE_GENERATOR`, `MAKE` |
| `update-alternatives.bbclass` `python __anonymous()` with `update_alternatives_enabled`, `ua_extend_depends` (and `gen_updatealternativesvardeps` on Scarthgap / Kirkstone, which writes only `<V>_VARDEPS` / `<V>_VARDEPS_<p>`) | 2 | nothing when the recipe inherits `native`, `cross`, `crosssdk` or `cross-canadian` or `TARGET_OS` is `mingw32`; else `DEPENDS:append " virtual/${MLPREFIX}update-alternatives"` unless `virtual/update-alternatives` is a **substring** of `PROVIDES` | the inherits, `TARGET_OS`, `PROVIDES` |
| `packagegroup.bbclass` first `python ()` | 1 | unless `PACKAGEGROUP_DISABLE_COMPLEMENTARY` is `1`: `PACKAGES` set to each package followed by its `-dbg`, `-dev` (and `-ptest` when `DISTRO_FEATURES` contains `ptest`), package by package; `ALLOW_EMPTY:<pkg> = "1"` for each package of the (new) list | `PACKAGES`, `PACKAGEGROUP_DISABLE_COMPLEMENTARY`, `DISTRO_FEATURES` |
| `kernel.bbclass` `python __anonymous()` | 3 | `STAGING_KERNEL_DIR` / `STAGING_KERNEL_BUILDDIR` = `os.path.join(WORKDIR, 'kernel-source' / 'kernel-build-artifacts')` when `KERNEL_PACKAGE_NAME` is not `kernel`; `KERNEL_IMAGETYPES` merged (`KERNEL_IMAGETYPE`, then `KERNEL_ALT_IMAGETYPE`, put first when not a word of it, `.strip()`); `KERNEL_IMAGETYPE_FOR_MAKE` (sorted set, `vmlinux.gz` as `vmlinux`) when empty; `PACKAGES:append " <kname>-image-<type.lower()>"` per type unless the recipe inherits `nopackages`. Not reproduced (still flagged): the per-image `FILES:`, `RDEPENDS:`, `PKG:`, `ALLOW_EMPTY:`, `pkg_postinst:` / `pkg_postrm:` writes, the flags. Refused: a `fitImage` type (`bb.error` on Wrynose), a non-ASCII type | those variables, `WORKDIR` when used |
| `kernel-devicetree.bbclass` `python ()` | 1 | unless `nopackages`: `PACKAGES:append " ${KERNEL_PACKAGE_NAME}-devicetree"`, and `" ${KERNEL_PACKAGE_NAME}-image-zimage-bundle"` when `KERNEL_DEVICETREE_BUNDLE` is `1` (text unexpanded, as python passes it) | the inherit, `KERNEL_DEVICETREE_BUNDLE` |
| the `python3` recipe's `python(){` (manifest) | 2 (Wrynose; Scarthgap = Kirkstone) | from `<THISDIR>/python3/python3-manifest.json`: `RPROVIDES:class-native`; per manifest key in file order (`object_pairs_hook=OrderedDict`) the `FILES:<pn>-<key>` appends of `files` and, when `INCLUDE_PYCS` is `1`, `cached` (Scarthgap / Kirkstone first `setVar` it to `''`), the `RDEPENDS:` / `RRECOMMENDS:` appends (`${PN}` words cut at their first `-`), `SUMMARY:` set; `PACKAGES` set to the new packages followed by the old. Not reproduced: the `ALLOW_EMPTY:${PN}-*` writes (literal names). Refused: no `# EOC` line, a non-ASCII header (`str.find` counts characters, `seek` bytes), a name repeated in an object, a field of another type than python iterates as text, `pgo` without `qemu-usermode` (`bb.fatal`) | `THISDIR`, `RPROVIDES`, `INCLUDE_PYCS`, `PACKAGES`, `PN`, `PACKAGECONFIG`, `MACHINE_FEATURES`; the file |

The manifest is read from the layer (a fixed path next to the recipe, which BitBake itself
records as a parse dependency with `bb.parse.mark_dependency`) and parsed with the rules of
python's `json.loads` that matter here; its content is not pinned by a hash: the function
text is what is verified, and it handles any manifest the same way. A manifest outside the
workspace or one that cannot be read leaves the writes flagged.

Rejected (each one or two values on the samples): the glib recipe's `find_meson_cross_files`
(`os.path.exists` on the build host), `psplash`'s anonymous python (the fetcher:
`bb.fetch2.Fetch(...).localpath`), `busybox.inc`'s `configmangle` function (one value per
release; its `if "${OE_DEL}":` tests a python string literal, which `MethodNode.eval` passes
to `bb.methodpool.insert_method` unexpanded, so the test is always true), OE-core's
class-extension `map_dependencies` / `map_depends_variable` (Scarthgap / Kirkstone
`native.bbclass`, `lib/oe/classextend.py`; flagged on the native variants anyway, see
"Overrides" for their `OVERRIDES`).

### References that cannot be followed exactly

Checked in BitBake 2.18.0 (yocto-kiss), 2.8 (Scarthgap) and 2.0 (Kirkstone), the same code
in all three, for acc-unfollowed (`kiss-image` `DEPENDS` was wrong and unflagged because
`inherit_defer ${IMGCLASSES}` was dropped):

- **`include` / `require`** (`ast.IncludeNode.eval` → `ConfHandler.include`): the argument
  is expanded (`data.expand`, python run) and **split on whitespace**; each word is
  included in order (`include_single_file`: the including file's directory, then `BBPATH`,
  `bb.utils.which`). An empty argument includes nothing, for `require` too (zero words).
  A word that names no file: `include` does nothing (`logger.debug2("CONF file '%s' not
  found")`), `require` raises `ParseError("Could not include required file ...")`.
- **`inherit`** (`BBHandler.inherit`): `d.expand(files).split()`, each word in order: a
  word in `BB_DEFER_BBCLASSES` is deferred, else `classes-<type>/<w>.bbclass` then
  `classes/<w>.bbclass` along `BBPATH`; not found is `ParseError("Could not inherit file
  ...")`; a class in `__inherit_cache` is not read again. **`inherit_defer`**
  (`InheritDeferredNode`) stores the text; `ast.finalize` expands and inherits it after the
  recipe and its bbappends.
- So a reference the replay cannot expand reads files BitBake does read (unless BitBake
  fails), and they may set any variable, before or after (`:append`, `:remove`, an override
  variant, a `?=` that then wins, anonymous python). A reference that is not found, closes a
  cycle, uses a directive the release lacks, or another fatal error stops BitBake's parse:
  there is no value to compare, and the reference stays a note.

**sous-chef** (`Replay::follow_partial`, `ReplayNotes::ref_effects`,
`DataStore::flag_causes`):

- A reference whose argument holds python or undefined variables and is not covered below:
  **every value is flagged**, with the cause `an inherit at <loc> could not be followed
  (<why>); the files it would read may change any value, <name> included`. So is every
  value after a reference followed with an uncertain value (`inherit_defer
  toolchain/${TOOLCHAIN}` while `OVERRIDES` holds python): another value reads other files.
  Measured on the three differentials with nothing narrowed (the two `bitbake.conf`
  references below unresolved): every compared value flagged (Wrynose: 656 equal values all
  flagged, `gmp-native` and `nativesdk-zlib` not evaluated because `PN` itself is flagged).
- `bitbake.conf`'s multiconfig `require` resolves exactly once `BB_CURRENT_MC` is set as
  BitBake sets it ("Multiconfig"): nothing on Wrynose, the empty
  `conf/multiconfig/default.conf` on Kirkstone / Scarthgap.
- **Partly followed** (the narrowing, all of it provable): the argument is expanded with a
  hole for each `${@...}` that cannot be evaluated although only its own code stands in the
  way (no uncertain substitution built it, it reads no value holding a hole;
  `DataStore::expand_with_holes`), and nothing else in the text may be uncertain. Each hole
  must have a known set of exact values (`pyexpr::candidates`): a list literal subscripted
  by anything gives one of its elements (`['', 'populate_sdk_ext']['linux' in
  d.getVar("SDK_OS")]`), `a if c else b`, `bb.utils.contains` / `contains_any` /
  `oe.utils.conditional` with five positional arguments and `oe.utils.ifelse` with three
  give one of their two value arguments (BitBake `lib/bb/utils.py`, OE-core
  `lib/oe/utils.py`: no other return), python raising fails the expansion. A word without a
  hole is read whatever the python gives, and is followed in order; a word with holes is one
  of a known list of word lists, each read on a copy of the store (`Replay::probe`, with the
  deferred inherits it adds), then dropped. The variables those files assign (with the
  override conditions of each write), the names their anonymous python writes and the
  effects of references inside them are recorded; a value is flagged when its base is one of
  them and the write may apply (every element of its override condition is in a known
  `OVERRIDES`, or `OVERRIDES` is uncertain). The cause: `an inherit_defer at <loc> could not
  be followed exactly (python in IMGCLASSES); populate_sdk_ext, which it may read and
  sous-chef did not, would change <name>`. A `:=` that expands a value so flagged is added
  to the effect (its stored text would lose the flag). `bb.data.inherits_class` of a class
  that may be read is not certain.
- **The host's `os.uname()`**: `include conf/machine-sdk/${SDKMACHINE}.conf` with
  `SDKMACHINE ??= "${BUILD_ARCH}"`, `BUILD_ARCH := "${@os.uname()[4]}"`. sous-chef never
  reads `os.uname()` of the host it runs on. Since build-host, `sous-chef.toml
  [build_host]` gives the build host's values (`arch`: `os.uname()[4]`, `os`:
  `os.uname()[0].lower()`; "The build host from `sous-chef.toml`" below); what follows here
  applies to a value `[build_host]` does not give. sous-chef takes `os.uname()[0]` and `[4]`
  (with `.lower()`) to be one
  path component without whitespace (on Linux: `Linux`, and the kernel's architecture name:
  `x86_64`, `aarch64`, `armv7l`). **This is the one assumption about the host, not about
  BitBake.** With it, an `include` / `require` word `<prefix><T><suffix>` reads, for each
  `T`, the first file of that shape along the search path, or nothing: every such file the
  replay can read is read on a copy, as above (OE-core's `conf/machine-sdk/*.conf`: plain
  `SDK_ARCH`, `SDK_CC_ARCH`, `SDK_MACHINE_FEATURES`, `ABIEXTENSION:class-nativesdk`).

  **The native and nativesdk `OVERRIDES` (acc-anon-models): kept uncertain.** There the
  first two entries are `${@os.uname()[0].lower()}` (`TARGET_OS` = `BUILD_OS`) and
  `${@d.getVar('TARGET_ARCH').replace("_", "-")}` (`TARGET_ARCH` = `BUILD_ARCH` =
  `os.uname()[4]`), and `WORKDIR`, `S`, `B`, `T`, `FILESPATH` (`FILESOVERRIDES`) and every
  path under them hold those values in their text. Three ways out were weighed:
  - *Narrowing the override decisions* (no host value assumed). Not provable: BitBake's
    selection loop (`getVarFlag`, `for o in self.overrides: ... elif a == o: match =
    active[a]; del active[a]`) keeps, for each active variant, the **first** position its
    override has in `OVERRIDES`, and the latest of those wins. An unknown entry before the
    known ones that repeats a known name (`class-native`) moves that variant to the front,
    so a second unknown entry naming another variant (`class-nativesdk`) would win. With
    entries that may be any text, no decision that an unknown entry could touch is
    certain; and a `:append:<o>` / `:remove:<o>` whose `<o>` is not a known entry applies
    exactly when an unknown entry is `<o>`. A narrowing needs an assumption about the
    host's values (that `os.uname()` gives no name the metadata uses as an override), which
    is not BitBake behaviour; it was not made.
  - *The server's own `os.uname()`*. The server may run on another host than the build (a
    workspace read over the network, a container): a wrong value would be certain and
    wrong. Not done.
  - *Values set by the user* (`sous-chef.toml`). Exact when set, unchanged when not. Done
    in build-host (below). Before it, measured on the recorded dumps with `BUILD_ARCH =
    x86_64`, `BUILD_OS = linux` pinned
    (a local experiment, not kept): flagged values Wrynose 30 to 7 (literal differs 5 to
    2), Scarthgap 37 to 17 (7 to 5), Kirkstone 64 to 42 (5 to 5), and no new unflagged
    difference once the class-extension writes below are flagged (before that fix the
    Scarthgap / Kirkstone `nativesdk-zlib` `DEPENDS` came out unflagged and short of the
    `nativesdk-` mapping).

  **Class-extension writes of the older `ClassExtender`** (Scarthgap / Kirkstone
  `lib/oe/classextend.py`, called from `nativesdk.bbclass`'s anonymous python and
  `multilib.bbclass`): `map_variable(v)` and `map_regexp_variable(v)` `d.setVar(v, ...)`,
  `map_depends_variable(v)` renames `v` to `v + "_NONML"` and sets `v` to
  `${@oe.classextend.get_depends('<v>', d)}`, `rename_packages()` does the same for
  `PACKAGES`. Since acc-anon-models the replay counts these as writes of `v` (and
  `PACKAGES`), so they are flagged; before, only Wrynose's `set_filter` / `map_packagevars`
  / `rename_package_variables` were seen: on the samples `nativesdk-zlib` `DEPENDS` was
  flagged only through the host entries of `OVERRIDES`, and its `PROVIDES` (equal after
  whitespace) not at all; it is flagged now.

- **The build host from `sous-chef.toml`** (build-host). `[build_host] arch` and `os` are
  what the host that runs BitBake reports; the python subset (`pyexpr`) evaluates exactly
  `os.uname()[4]` to `arch` and `os.uname()[0].lower()` to `os`, and nothing else of `os`
  (`os.uname()[0]` not lowered stays unevaluated: `os` gives the lowered name only, and
  `uname -s` text such as `Linux` is lowered on load as python's `str.lower` does on ASCII).
  A value not given stays as described above. BitBake computes these once, in the
  `bitbake.conf` `:=` lines, in the BitBake server process (`os.uname()` of that host);
  everything else that holds them reads `BUILD_ARCH` / `BUILD_OS` through ordinary
  metadata, which the replay already follows. The host reads at parse time, checked in
  `meta/conf/bitbake.conf` and `meta/classes*` of each release (Wrynose
  `yocto-kiss/openembedded-core`, Scarthgap and Kirkstone `releases/<name>/openembedded-core`):

  | Read | Where | Wrynose | Scarthgap | Kirkstone | Given by `[build_host]` |
  |---|---|---|---|---|---|
  | `os.uname()[4]` | `BUILD_ARCH :=`, `bitbake.conf` | 137 | 134 | 130 | yes, `arch` |
  | `os.uname()[0].lower()` | `BUILD_OS :=`, `bitbake.conf` | 138 | 135 | 131 | yes, `os` |
  | `time.strftime(..., time.gmtime())` | `DATE :=` / `TIME :=`, `bitbake.conf` | 203-204 | 200-201 | 196-197 | no: the clock, not a property a user can state |
  | `sys.executable` | `PYTHON =`, `bitbake.conf` | 593 | 574 | 566 | no: the interpreter path of the BitBake process |
  | `oe.utils.cpu_count()` (`len(os.sched_getaffinity(0))`, clamped) | `BB_NUMBER_THREADS`, `PARALLEL_MAKE`, `XZ_THREADS`, `ZSTD_THREADS ?=`, `bitbake.conf` | 863-876 | 867-880 | 854-867 | no: the affinity of the BitBake process, which `taskset` or a cgroup changes per run |
  | `os.getuid()` | `HOST_USER_UID :=`, `insane.bbclass` | 1038 | 1099 | 960 | no: the user running BitBake; only QA reads it |
  | `lsb_distro_identifier(d)` (`/etc/os-release` and friends) | `NATIVELSBSTRING`, `base.bbclass` `ConfigParsed` handler | yes | yes | yes | no: a handler sous-chef does not run (above) |

  `platform.system()` (`sstate.bbclass`), `platform.uname()` (`buildstats.bbclass`),
  `socket.gethostname()` (`icecc.bbclass`) and the `os.environ` reads are in task or event
  code, not parse-time values. What becomes certain with `arch` / `os` given, checked on all
  three releases (the same text): `BUILD_ARCH`, `BUILD_OS`, `BUILD_SYS`
  (`${BUILD_ARCH}${BUILD_VENDOR}-${BUILD_OS}`), `SDKMACHINE ??= "${BUILD_ARCH}"` (so
  `include conf/machine-sdk/${SDKMACHINE}.conf` reads one file exactly, and with it
  `SDK_ARCH`), `SDK_OS = "${BUILD_OS}"` (`bitbake.conf` lines 177-178 / 826 on Wrynose,
  174-175 / 830 on Scarthgap, 170-171 / 819 on Kirkstone), in native recipes `TARGET_ARCH` /
  `TARGET_OS` / `HOST_ARCH` / `HOST_OS` / `PACKAGE_ARCH` (`native.bbclass`: `${BUILD_ARCH}` /
  `${BUILD_OS}`, lines 14-36 on Wrynose and Scarthgap, 8-30 on Kirkstone), in nativesdk
  recipes the same names through `${SDK_ARCH}` / `${SDK_OS}`, `TRANSLATED_TARGET_ARCH` (`d.getVar('TARGET_ARCH').replace("_",
  "-")`, `x86-64`), the first two `OVERRIDES` entries and every value decided by them
  (`WORKDIR`, `S`, `B`, `FILESPATH`, `CFLAGS`, override variants). Images' `IMGCLASSES`
  word `['', 'populate_sdk_ext']['linux' in d.getVar("SDK_OS")]` evaluates, so
  `populate_sdk_ext` is inherited as in BitBake. Measured (docs/differential.md, "After
  build-host"): with `arch = "x86_64"`, `os = "linux"` (the recorded dumps' `BUILD_ARCH` /
  `BUILD_OS`) no value became certain and different; flagged values went from 30 / 37 / 64
  to 7 / 17 / 42 (Wrynose / Scarthgap / Kirkstone). A wrong `[build_host]` makes these
  values certain and wrong: it must be what the BitBake host reports.
- **The build host from a build's log**. With no `[build_host]`, the values come from the
  console logs BitBake left in the build directory. BitBake writes one for each run to
  `${LOG_DIR}/cooker/${MACHINE}/${DATETIME}.log` (`BB_CONSOLELOG`, `LOG_DIR` =
  `${TMPDIR}/log`), and `base.bbclass` prints a `Build Configuration:` block with
  `BUILDCFG_VARS`, which holds `BUILD_SYS`:
  `${BUILD_ARCH}${BUILD_VENDOR}-${BUILD_OS}`, `BUILD_VENDOR = ""`. So `x86_64-linux` is
  `os.uname()[4]` and `os.uname()[0].lower()` of the host that ran that build. A run that
  only parses (`bitbake -p`, `bitbake -e`) prints no block and leaves an empty log. The 50
  newest logs under `tmp` and `tmp-*` are read, 256 KiB of each. Nothing is taken when no log
  has the block, when two logs name different hosts, when `BUILD_SYS` has more than two parts
  (a `BUILD_VENDOR`), or when the logs are outside the build directory. Two limits: a
  configuration that sets `BUILD_ARCH` or `BUILD_OS` itself shows its own value in the log,
  not the host's; and a build directory moved to another host names the old one until a
  build runs there. `[build_host]` corrects both. The log text was checked on Wrynose.

- **A file the index does not hold**: the replay reads statements from the index, so an
  `include` / `require` / `inherit` of a file that exists on disk (inside the workspace)
  but is not indexed (a `.cfg`, any kind the index does not take) was a silent no-op for
  `include`. It now flags every value ("... is not in the index").
- **Names `expandKeys` cannot expand** (`ast.finalize` → `bb.data.expandKeys`: every key
  with `${` is expanded and renamed when the expansion differs, `renameVar` onto the new
  name): a key whose expansion holds python, or names a variable something may still set,
  may be renamed onto any name its literal text allows, or onto an override or `:append`
  of its base (`VAR:${X}` may become `VAR:append`); those values are flagged
  (`ReplayNotes::renamable_keys`). A key that is incomplete only because a name is
  certainly unset is not renamed by BitBake either (`d.expand` leaves `${X}`, the key does
  not change): `RDEPENDS:${KERNEL_PACKAGE_NAME}-base` outside kernel recipes flags nothing.

- **Python library functions** (`oe.utils.make_arch_independent(d)` in `allarch.bbclass`): when
  anonymous python, a `def` it calls, or a handler run during the parse hands `d` to a function
  of a module in a layer's `lib/`, the names that function writes by literal (and those of the
  functions of its module it calls) are flagged like the caller's own writes, at the point
  BitBake runs the caller, so no include or inherit decision depends on them
  (`Replay::library_writes`). The module is read from the layers as they are; with several
  copies the writes of each count.

- **Event handlers run during the parse** (`addhandler`; `ast.finalize` fires
  `RecipePreFinalise`, `RecipePreDeferredInherits`, `RecipePostKeyExpansion` and
  `RecipeParsed` on the recipe's datastore; `bb.event.fire` calls a handler without
  `eventmask` for every event): the replay emulates `base_eventhandler`'s
  `RecipePreDeferredInherits` branch and the class-extension handlers ("Class-extended
  variants"); any other such handler (OE-core's `find_intercepts`,
  `allarch_package_arch_handler`, `devupstream_virtclass_handler`,
  `mcextend_virtclass_handler`, a layer's own) now has the names it writes by literal
  flagged, like anonymous python (`Replay::other_parse_handlers`). Handlers for
  `ConfigParsed` (`base_eventhandler` sets `NATIVELSBSTRING`, `ORIGNATIVELSBSTRING`,
  `BB_VERSION` there) are still neither run nor flagged.

Measured after the narrowing (docs/differential.md): no value changed class on Wrynose
or Scarthgap; on Kirkstone `core-image-minimal` `PACKAGES` is now "equal, but flagged"
(`populate_sdk_base` / `populate_sdk_ext` behind the python of `IMGCLASSES`); `kiss-image`
`DEPENDS` is followed into `image_types_wic` and flagged for its own python
(`bb.utils.contains_any("BUILD_ARCH", ...)`, the host again).

### Legacy syntax

Before Yocto 3.4 ("honister") overrides were written with `_`: `VAR_append`, `VAR_foo`,
`RDEPENDS_${PN}`. It is no longer accepted. We recognise it only to report it. Detection must
not produce false positives, because underscores are normal in names (`do_install`,
`SRCREV_machine`, `BBFILE_PRIORITY_core`, `LAYERSERIES_COMPAT_core`, `PACKAGECONFIG_CONFARGS`).
Treat a name as legacy when it ends in, or contains as a `_`-separated element,
`append` / `prepend` / `remove`; or when a known package-scoped variable (`FILES`, `RDEPENDS`,
`RRECOMMENDS`, `RSUGGESTS`, `RPROVIDES`, `RCONFLICTS`, `RREPLACES`, `ALLOW_EMPTY`, `SUMMARY`,
`DESCRIPTION`, `pkg_postinst`, `pkg_prerm`, ...) is followed by `_${PN}` or `_<package name>`;
or when the suffix is a known override (a machine, distro or class override from the index).

What BitBake itself does (`data_smart.py` `setVar`, master 2026-11): any variable name that
contains the substring `_append`, `_prepend` or `_remove` (except `__anon_*`) is fatal ("contains
an operation using the old override syntax"). Other legacy forms (`RDEPENDS_${PN}`,
`VAR_qemux86`) are silently a *different variable* in modern BitBake.

What the parser implements (`split_var` in `src/parse/parser.rs`): it splits the part before
the first `:` on `_` outside `${...}` and takes the first split point `i >= 1` where element
`i` is `append` / `prepend` / `remove`, or where the first `i` elements are a package-scoped
variable (`FILES`, `RDEPENDS`, `RRECOMMENDS`, `RSUGGESTS`, `RPROVIDES`, `RCONFLICTS`,
`RREPLACES`, `ALLOW_EMPTY`, `SUMMARY`, `DESCRIPTION`, `SECTION`, `LICENSE`, `CONFFILES`,
`INSANE_SKIP`, `PKG`, `pkg_preinst`, `pkg_postinst`, `pkg_postinst_ontarget`, `pkg_prerm`,
`pkg_postrm`; the longest matching name wins) and element `i` starts with `${` or a lowercase
letter (OE package names are lowercase; `FILES_SOLIBSDEV` is a real variable). Then `base` is
the text before that point and the remaining `_` elements are the overrides. The third rule
(suffix is a known machine/distro/class override) needs the index and is **not** applied by
the parser; lint does it.

### Functions

```
do_install() {                       shell function / task
    ...
}
do_install:append() { ... }          override syntax applies to function names
python do_foo() { ... }              python function / task
python () { ... }                    anonymous python, run after parsing
python __anonymous() { ... }         same
fakeroot do_bar() { ... }            run under pseudo
fakeroot python do_baz() { ... }
def helper(d):                       top-level python def, body is the indented block
    ...
```

A shell or `python` function body ends at the first line that is exactly `}` in column 0
(trailing whitespace after the `}` is allowed; see "Lines").

**The `func` flag of renamed and keyword functions** (BitBake 2.18.0 `lib/bb/parse/ast.py` `MethodNode.eval` and
`lib/bb/data_smart.py` `renameVar`, `setVar`): `MethodNode.eval` does
`setVar(name, body, parsing=True)` and `setVarFlag(name, "func", 1)` with the name as
written. For `pkg_postinst:${PN}:prepend () {` the `setVar` puts the body in the prepend
list of `pkg_postinst:${PN}` and the flag lands on the separate name
`pkg_postinst:${PN}:prepend`. `expandKeys` then renames `pkg_postinst:${PN}` to
`pkg_postinst:busybox` with `renameVar`, which copies the value and only the
`_append` / `_prepend` / `_remove` flags; `func` is lost. So in BitBake
`getVarFlag("pkg_postinst:busybox", "func")` is `None` and `bitbake -e` prints it as a
variable (`pkg_postinst:busybox="..."`, checked in the busybox dump of the differential
run), although its text is the shell body. sous-chef keeps the same flags
(`raw_flag(name, "func")`), and `DataStore::is_function` answers the question tools need,
"is this value a function body": the flag, or a name a function statement wrote (followed
through `expand_keys`).

### Directives

```
inherit a b c                        inherit classes (names may contain ${VAR})
inherit_defer a                      like inherit, evaluated at the end of parsing
require path/file.inc                include; error if not found
include path/file.inc                include; silently ignored if not found
include_all path/file.inc            include path/file.inc from every BBPATH entry
addtask do_x after do_a before do_b  "do_" optional; several names allowed
deltask do_x
addhandler name
EXPORT_FUNCTIONS do_x do_y           in class foo: do_x defaults to calling foo_do_x
```

Checked against BitBake master (2026-11) and the release branches on GitHub
(`openembedded/bitbake`), plus the BitBake User Manual
(`doc/bitbake-user-manual/bitbake-user-manual-metadata.rst`, "inherit_defer Directive",
"include_all Directive"):

- `inherit_defer` (`inherit_defer\s+(.+)`): present in bitbake 2.8 (Yocto 5.0 scarthgap),
  absent in 2.6. The text is stored unexpanded and inherited at the end of parsing, so
  `${VAR}` / `${@...}` see the final values; an empty expansion is a no-op. Classes listed in
  `BB_DEFER_BBCLASSES` are deferred even when written with plain `inherit`. The argument is
  everything after the keyword, `#` included (no comment stripping), for both `inherit` forms.
- `inherit_defer` **before bitbake 2.8** (checked against
  `lib/bb/parse/parse_py/BBHandler.py` and `ConfHandler.py` on branch `2.0` (Kirkstone,
  head `a9f09b9e`) and branch `2.6`): there is no such directive. `BBHandler.feeder` tries
  `__inherit_regexp__ = inherit\s+(.+)` with `re.match`, which needs whitespace right after
  `inherit` and so does not match `inherit_defer x`; no other BBHandler pattern matches, and
  the line goes to `ConfHandler.feeder`, where it is not an assignment, `include`, `require`,
  `export` or `unset`, so it raises `ParseError("unparsed line: 'inherit_defer x'")`. The file
  fails to parse. The replay records such a line as a reference issue
  (`RefProblem::NotInRelease(InheritDefer)`), inherits nothing for it and goes on with the
  rest of the file. Lint reports the directive to the user: `hygiene/release-syntax`, for
  a layer checked against a release without it.
- `BB_DEFER_BBCLASSES` is newer still: absent from `BBHandler.py` on branches `2.8`, `2.10`
  and `2.12`, present on `master` (2026-11). Settled (2026-11-17) in the BitBake
  clone of the live environment: added by commit `8e741b2e8` ("ast/BBHandler: Add support
  for BB_DEFER_BBCLASSES", 2025-06-12, `git describe --contains`: `2.15.0~2`); `git show
  origin/<branch>:lib/bb/parse/parse_py/BBHandler.py` has it on `2.16` and `2.18`, not on
  `2.12` (there is no `2.14` branch). **First release: BitBake 2.16 (Whinlatter).** The
  replay still honours it on every release.
- `include_all` (`include_all\s+(.+)`, ConfHandler): present in bitbake 2.12 (Yocto 5.2
  walnascar), absent in 2.10. It includes `<entry>/<path>` for every distinct `BBPATH` entry,
  left to right; the including file's directory is **not** searched; missing files are not an
  error.
- `addtask` (`addtask\s+([^#\n]+)`; a `#` ends the arguments): the text is split on the
  literal strings `" before "` and `" after "` (single spaces; a tab does not separate). The
  task names are the text before the first keyword and may be several words (each is added).
  `before` / `after` may come in any order and be repeated; quirk: two `after` (or `before`)
  groups separated by the other keyword are concatenated **without a space**
  (`addtask x after a before b after c` gives after = `ac`); the parser reproduces this and
  emits a diagnostic. `do_` is prepended to the task and every dependency that lacks it
  (`bb.build.ensure_task_prefix`) when the task is added; the AST keeps names as written.
- `deltask` (`deltask\s+([^#\n]+)`) and `addhandler` (`addhandler\s+(.+)`) take several
  space-separated names; the AST `name` field holds them joined with single spaces.
  `deltask` expands its argument; `addhandler` does not.
- `EXPORT_FUNCTIONS` takes space-separated names.
- `addpylib` (`__addpylib_regexp__ = addpylib\s+(.+)\s+(.+)`, `re.match`, greedy: with
  more than two words the first group takes all but the last). Checked in BitBake
  `lib/bb/parse/parse_py/ConfHandler.py` `feeder` and `lib/bb/cookerdata.py` on branch
  `2.18` (`6e260eb6a`), branches `2.0`, `2.2` and `2.4`, and `git describe --contains
  afb8478d3` = `2.3.1~96` (the commit that added it). **First release: BitBake 2.4
  (Mickledore)**: on `2.0` (Kirkstone) and `2.2` (Langdale) `feeder` has no such pattern
  and the line ends in `raise ParseError("unparsed line: ...")`, so the file fails to parse.
  From 2.4 on, `feeder` accepts it only `if baseconfig and conffile and m`: `conffile` is
  false when `BBHandler.feeder` (recipes, classes, `.inc`) falls through to
  `ConfHandler.feeder`, and `baseconfig` is true only for the files `cookerdata` passes to
  `parse_config_file` (`bb.parse.handle(fn, data, include, baseconfig=True)`): the
  `-r` prerun files, `conf/bblayers.conf`, each layer's `conf/layer.conf`,
  `conf/bitbake.conf` and the `-R` postrun files. A file any of those *includes* is parsed by
  `ConfHandler.include_single_file` with `bb.parse.handle(fn, data, True)`, `baseconfig`
  false, so `addpylib` in `local.conf`, a machine or distro conf, or a file `layer.conf`
  includes is an "unparsed line" too. `ast.PyLibNode.eval` expands the directory, appends it
  to `sys.path` and imports the namespace (and the modules its `BBIMPORTS` lists); it sets no
  variable. sous-chef: `StatementKind::AddPyLib`, no edge, no effect on the replay;
  `hygiene/parse-error` reports it outside `conf/layer.conf` / `conf/bitbake.conf` /
  `conf/bblayers.conf` on every release, and there on a release without
  `Feature::AddPyLib`. (The prerun and postrun files are not known to sous-chef.)

### Configuration fragments

Checked in BitBake `lib/bb/parse/parse_py/ConfHandler.py` (`__addfragments_regexp__`,
`feeder`) and `lib/bb/parse/ast.py` (`AddFragmentsNode`, `handleAddFragments`) on the
branches `2.10`, `2.12` (head `ac0973009`), `2.16` (head `713fbbdb9`) and `2.18` (the live
environment, `6e260eb6a`, BitBake 2.18.0), the tags `yocto-5.1.4`, `yocto-5.2.4`,
`yocto-5.3`, `yocto-6.0`, the history of both files (`f68774670` "parse: add support for
'addfragments' directive", 2024-12-05; `ed9a3ca94` flagged variables; `3b9d7bea9` built-in
fragments, 2025-06-18, first in yocto-5.3; `406b1e3de` / `79fff3f42` fatal "Could not find
fragment"; `cfddce7ab` error for a built-in fragment next to an assignment; `5ed1dee9a`
`_BB_SKIP_FRAGMENTS`), `lib/bb/utils.py` `get_file_layer`, and OE-core
`meta/conf/bitbake.conf` (Wrynose, lines 813-822).

- **Where.** OE-core's `bitbake.conf` includes `conf/site.conf`, `conf/auto.conf`,
  `conf/toolcfg.conf` (written by `bitbake-config-build` / `bitbake-setup`, in the build
  directory, found on `BBPATH`) and `conf/local.conf`, then sets
  `OE_FRAGMENTS_PREFIX ?= "conf/fragments"`,
  `OE_FRAGMENTS_METADATA_VARS ?= "BB_CONF_FRAGMENT_SUMMARY BB_CONF_FRAGMENT_DESCRIPTION"`,
  `OE_FRAGMENTS_BUILTIN ?= "machine:MACHINE distro:DISTRO"` and runs
  `addfragments ${OE_FRAGMENTS_PREFIX} OE_FRAGMENTS OE_FRAGMENTS_METADATA_VARS OE_FRAGMENTS_BUILTIN`,
  **before** `include conf/machine/${MACHINE}.conf` and `include conf/distro/${DISTRO}.conf`.
  ConfHandler parses a file into statements and evaluates them in order, so the directive
  sees everything the earlier includes set and the machine and distro confs see its result.
- **Syntax.** BitBake 2.12 (Walnascar): `addfragments\s+(.+)\s+(.+)\s+(.+)`; from 2.16
  (Whinlatter): `addfragments\s+(.+)\s+(.+)\s+(.+)\s+(.+)`. `re.match` on the line (after
  `rstrip`), every group greedy, so extra words go to the first group (`a b c d` with three
  groups is `a b` / `c` / `d`). A line the release's regex does not match is "unparsed line"
  (a parse error): the three-argument form on 2.16 and later, anything on 2.10 and earlier,
  where the directive does not exist. The test is in `ConfHandler.feeder` with no `baseconfig`
  condition, so BBHandler accepts it in a recipe too. Groups are used unexpanded: the first
  is a path prefix (expanded when the file name is built), the others are variable names.
- **Evaluation** (`AddFragmentsNode.eval`, 2.18): return at once if `_BB_SKIP_FRAGMENTS` is
  `1` (2.16 and later; set by `bitbake-config-build`). Read `fragments = getVar(<2nd>)`,
  `BBLAYERS`, `getVar(<3rd>).split()` and, from 2.16, the built-in map
  `{prefix: variable}` from `getVar(<4th>).split()` split on `:` (an unset list variable or
  a word without `:` is a python exception). Return if `fragments` is empty. Warn when two
  built-in fragments name the same prefix (the last wins). Then for each word `f` of
  `fragments`, in order:
  - **built-in** (2.16+, `check_and_set_builtin_fragment`): `prefix, value =
    f.split('/', 1)`; when `prefix` is in the map, `bb.fatal` if
    `getVar(<variable>, noweakdefault=True)` is not `None` ("A builtin fragment '...' is
    used while MACHINE has already got an assignment"; a `??=` default is allowed), else
    `setVar(<variable>, value, parsing=True)` with the history pointing at the last `set`
    or `append` (`=` / `+=`) of the fragments variable whose value contains `f`
    (`toolcfg.conf:6` "kiss (OE_FRAGMENTS contains "distro/kiss")" in the live dump).
  - **named** otherwise: `layerid, name = f.split('/', 1)` (a word without `/` raises
    `ValueError`); the file is `<prefix>/<name>.conf` expanded, looked for under each
    `BBLAYERS` entry in order (`os.path.join(entry, file)`), the first that exists **and**
    whose collection (`bb.utils.get_file_layer`: the `BBFILES_PRIORITIZED` entry it matches,
    else the collection with the longest `BBFILE_PATTERN` regex that `re.match`es the path)
    is `layerid` wins. So `core/yocto/sstate-mirror-cdn` is
    `meta/conf/fragments/yocto/sstate-mirror-cdn.conf` of the layer whose collection is
    `core`. It is included like `include` (`ConfHandler.include`, "include fragment"); then
    for each variable `v` of the third argument: `setVarFlag(v, f, getVar(v))` and
    `setVar(v, None)` (the fragment's summary moves to a flag named after the fragment).
    Not found: `bb.fatal("Could not find fragment ...")` on 2.16 and later, `bb.error` (and
    go on) on 2.12.
- **sous-chef** (`src/eval/replay.rs` `add_fragments`, `Release::has(Feature::AddFragments)`
  / `Feature::BuiltinFragments`): the parser makes a line with at least three arguments a
  `StatementKind::AddFragments { rest }` (no diagnostic; fewer
  arguments stay an unknown statement with "unparsed line"), and
  `Statement::add_fragments` / `AddFragments::groups` reproduce the regex; the index stores
  it as kind `addfragments` with an `addfragments` edge whose target is always unresolved
  (the files follow from the evaluated fragments variable, never from the file alone). The
  replay does the above at the statement's place, with these differences: `BBLAYERS` is
  the workspace's layer list (canonical roots, the `LAYERDIR` gap); the
  `BBFILES_PRIORITIZED` step of `get_file_layer` is skipped (a `.conf` never matches a
  `.bb` glob in practice); a fatal error, an unknown fragment, a fragment list that needs
  python or undefined variables, and the directive on a release without it are
  `ReplayNotes::references` entries (`RefProblem::Fatal`, `NotFound`, `Python` /
  `Undefined`, `NotInRelease`) and the replay goes on; when the list cannot be expanded,
  the variables of the built-in map are flagged (`ReplayNotes::unresolved_vars`: their
  values carry the fragments variable in `unresolved`). A `machine` / `distro` given to the
  evaluator wins over a built-in fragment and does not count as an earlier assignment.

## Finding files

- `BBPATH` is the search path: by convention each `layer.conf` does `BBPATH .= ":${LAYERDIR}"`,
  so it is the layer roots in `BBLAYERS` order (the build directory comes first).
- `require` / `include`: an absolute path is used as is. A relative path is tried relative to
  the including file's directory, then against each `BBPATH` entry.
- Classes: `inherit foo` looks for `classes-recipe/foo.bbclass` then `classes/foo.bbclass` on
  `BBPATH`. Global `INHERIT` looks for `classes-global/foo.bbclass` then `classes/foo.bbclass`.
  The split directories exist since Yocto 4.1; older layers only have `classes/`.
- `base.bbclass` is always inherited globally.
- Recipes and appends: the `BBFILES` globs set in each `layer.conf`, typically
  `${LAYERDIR}/recipes-*/*/*.bb` and `.bbappend`.

Checked against BitBake master (commit `5495a547`, 2026-11-16), and reproduced by
`src/workspace/resolve.rs`:

- **`include` / `require` search order** (`parse/parse_py/ConfHandler.py`
  `include_single_file`, which the `IncludeNode` of every file kind calls): the argument is
  expanded and split on whitespace, each word is one file. A file whose name equals the
  including file's name is skipped. A relative name is looked up with `bb.utils.which` along
  `"<dirname of the including file>:" + BBPATH`: the including file's directory first, then
  each `BBPATH` entry left to right; the first path that **exists** (`os.path.exists`, so a
  directory also stops the search, and then fails to parse) wins. Not found: `include` is
  silent, `require` is a parse error ("Could not include required file").
- **Class search order** (`parse/parse_py/BBHandler.py` `inherit`): the whole `BBPATH` is
  searched for `classes-<type>/foo.bbclass` before any entry is searched for
  `classes/foo.bbclass`. So `classes-recipe/foo.bbclass` in the *last* layer beats
  `classes/foo.bbclass` in the first. `<type>` is the datastore's `__bbclasstype`: `global`
  while the base configuration is parsed (so for `INHERIT` and for any `inherit` inside a
  class reached from it), `recipe` for recipes (`cookerdata.py`). A name ending in `.bbclass`
  is looked up on `BBPATH` as given; an absolute name is used as is. The including file's
  directory is not searched. Not found is a parse error. A class already inherited
  (`__inherit_cache`) is not parsed again.
- **`inherit` inside a class** (checked 2026-11-17 on BitBake 2.18, `6e260eb6a`:
  `BBHandler.py` `inherit`, `cookerdata.py` `CookerDataBuilder.__init__` and
  `parseConfigurationFiles`; and on branch `2.0`): the context is not a property of the class
  but of the datastore when the `inherit` runs. `inherit` reads
  `d.getVar("__bbclasstype", False)` for every name; `cookerdata` sets it to `global` on
  `basedata` (before any configuration file) and to `recipe` on every multiconfig's data
  after `parseConfigurationFiles` (`mcdata[mc].setVar("__bbclasstype", "recipe")`). So an
  `inherit` in a class that `INHERIT` (or `base`) pulls in is searched
  `classes-global/`, `classes/`; the same class inherited from a recipe searches
  `classes-recipe/`, `classes/`. A class is parsed once per datastore (`__inherit_cache`):
  one reached through `INHERIT` is already in the recipe datastore's cache and is not parsed
  again in recipe context. A class in `classes-recipe/` can only be reached in recipe context
  and one in `classes-global/` only in global context (neither search looks in the other's
  directory), so their `inherit`s are recipe-only and global-only. A class in `classes/` is
  reachable from both: OE-core's `meta/classes/sign_rpm.bbclass` (also `sign_ipk`,
  `sign_package_feed`) says `inherit sanity`, and `sanity` is in `classes-global/`, found
  because those classes are used through `INHERIT`. BitBake 2.0 has no `__bbclasstype`
  (`inherit` looks for `classes/<name>.bbclass` only). sous-chef: the scanner resolves an
  `inherit` in a `classes/` class in both contexts (on a release with
  `Feature::SplitClassDirs`); it is resolved when either search finds the class, and
  `edges.context` records `recipe`, `global` or `both`; when the two find different files
  there is an edge for each. An `inherit` in an `.inc` follows what reaches the `.inc` (w9,
  below: "Which handler parses an included file"). The replay follows the context it is
  actually in.
- **Global classes** (`cookerdata.py`): the configuration inherits `["base"] + INHERIT`, in that
  order, after the configuration files, each with `__bbclasstype = "global"`.
- **bbappend matching** (`cooker.py` `get_file_appends`): with `b` the append's file name with
  `.bbappend` replaced by `.bb` and `f` the recipe's file name, the append applies when
  `b == f`, or when `b` contains `%` and `b.startswith(f[:b.index('%')])`. Only file names
  are compared, never directories.
- **`BBPATH`** is whatever the configuration leaves in the variable: OE layers usually do
  `BBPATH .= ":${LAYERDIR}"` but some prepend (`BBPATH =. "${LAYERDIR}:"`), so sous-chef reads
  the value from `bblayers.conf` and the layer confs instead of assuming the layer order
  (`layers::read_bbpath`). Changes made later in `bitbake.conf` are not seen.
- **`BBPATH` from the environment** (BitBake 2.18.0 `lib/bb/cookerdata.py`
  `findTopdir` and `lib/bb/data.py` `inheritFromOS`; OE-core `scripts/oe-buildenv-internal`
  line 82, `BBPATH=$BUILDDIR` / `export BBPATH`, sourced by `oe-init-build-env` and by
  bitbake-setup's `init-build-env`; the live curl dump shows `from env data.py:105
  [inheritFromOS]` as the first `BBPATH` operation): BitBake starts with `BBPATH` = the build
  directory. A bitbake-setup `bblayers.conf` sets only `BBLAYERS`, so this is how
  `include conf/site.conf`, `conf/toolcfg.conf` and `conf/local.conf` in `bitbake.conf` find
  the build directory's files. sous-chef seeds `BBPATH` with the build directory in the
  replay and in `layers::read_bblayers` (so the index edges agree); a `BBPATH = ...` in
  `bblayers.conf` replaces it, a `?=` keeps it (kas writes `BBPATH ?= "${TOPDIR}"`, the same
  value).

sous-chef differences: only files inside the workspace (layer roots and the build directory)
are ever found; `BBMASK` is not applied by `recipe_files` (the index applies a static one,
see "What the static evaluator cannot do").

Static expansion of reference arguments (`resolve::expand_with`): the scanner resolves
`${VAR}` in `require` / `include` / `inherit` arguments only for values that follow from the
file's own path. From OE-Core `meta/conf/bitbake.conf` and `meta/conf/layer.conf` (master
2026-11): `PN` and `PV` come from the recipe file name (`bb.parse.vars_from_file`: split on
`_`, at most three parts, `PV` defaults to `1.0`), `BPN` is `PN` with the
`SPECIAL_PKGSUFFIX` suffixes (`-native -cross -initial -intermediate -crosssdk
-cross-canadian`) pruned (plus `MLPREFIX`, which is empty for a plain recipe), `BP` is
`${BPN}-${PV}`, `THISDIR` is the directory of the file being parsed, and `COREBASE` is
`os.path.normpath("${LAYERDIR}/../")` of OE-Core's layer (collection `core`). Anything else
is left to the evaluator.

## Recipes, bbappends and data files

Which files BitBake collects as recipes and bbappends, in which order, and which files in a
layer are not metadata at all. Checked against BitBake master (2026-11) and 2.18.0
`lib/bb/cooker.py`; reproduced by `src/workspace/resolve.rs` and `src/index/scan.rs`.

- **`BBFILES` expansion** (`cooker.py` `collect_bbfiles`): the words of `BBFILES` are sorted
  (stably) by the priority of the collection whose `BBFILE_PATTERN` matches the glob text,
  lowest first; a word that is a directory (`os.path.isdir`) is walked for `.bb` /
  `.bbappend` (`find_bbfiles`, `os.walk` order); any other word is expanded with
  `glob.glob` (not recursive; `*` does not match a leading `.`), a word that matches nothing
  but exists is kept as is, and the matches are taken in `sorted(globbed)` order; duplicates
  are dropped (first kept); `BBMASK` regexes are applied afterwards and only names ending in
  `.bb` / `.bbappend` are kept (a directory a glob matches is not walked). The `.bbappend`
  files are kept in this order, which is the order `get_file_appends` returns them in, so
  appends apply **lowest layer priority first** (the highest priority layer has the last
  word), ties in `BBFILES` order.
- **The sort is a string sort** (BitBake 2.18.0
  `lib/bb/cooker.py` `CookerCollectFiles.collect_bbfiles`, `for g in sorted(globbed)`):
  Python compares `str` by code point, so `-` (U+002D) sorts before `/` (U+002F) and
  `.../recipes-x/foo-bar/a_%.bbappend` comes before `.../recipes-x/foo/a_%.bbappend`; the
  `foo/` append is applied last. A `Path` comparison (component by component) gives the
  opposite. sous-chef compares the path strings by code point (`resolve::py_str_cmp`); a
  byte that is not valid UTF-8 counts as `U+DC00 + byte`, as Python's `surrogateescape`
  decoding of file names makes it (exact for single invalid bytes; for a longer invalid
  sequence Rust's and Python's decoders agree on which bytes are invalid as both follow
  the Unicode "maximal subpart" rule, not separately checked). The same order breaks ties
  between recipe files of one layer in provider selection and `query::find_recipes`.
  `find_bbfiles` (a directory in `BBFILES`) is not sorted by BitBake; sous-chef sorts it the
  same way for determinism.
  Confirmed against `bitbake-layers show-appends` on the live environment (BitBake 2.18.0, meta-arm
  `673e8d7c`): `optee-ftpm/optee-os_%.bbappend` comes before `optee/optee-os_%.bbappend`.

**A bbappend that matches no recipe** (checked in `cooker.py`
`show_appends_with_no_recipes`, master and branches `2.0` and `2.8`): BitBake stops with a
fatal error ("No recipes available for"). On BitBake 2.0 (Kirkstone) and 2.8 (Scarthgap)
`BB_DANGLINGAPPENDS_WARNONLY` set makes it a warning; master has no such variable. Settled
in the BitBake clone of the live environment: commit `fca9c9e3c` ("cooker: Drop support for
BB_DANGLINGAPPENDS_WARNONLY", 2024-11-21); `lib/bb/cooker.py` has it on branch `2.10`, not on
`2.12`. **Last release with it: BitBake 2.10 (Styhead); fatal from 2.12 (Walnascar).** The
`layers` tool (`show: appends`) and `org/append-no-match` report these appends. A bbappend
under a `BBFILES_DYNAMIC` entry whose collection is absent is not collected at all, so
BitBake neither applies nor reports it (live: meta-arm's
`dynamic-layers/meta-tpm2/.../tpm2-tools_5.7.bbappend` is not in `show-appends`).
**`BBFILES_DYNAMIC`** (checked in BitBake 2.18.0 `6e260eb6` `lib/bb/cookerdata.py`
`parseConfigurationFiles`, after the layer confs): the value is split on whitespace; each
word must be `<collection>:<glob>` (split on the first `:`; anything else is fatal,
"BBFILES_DYNAMIC entries must be of the form {!}<collection name>:<filename pattern>"); a
leading `!` inverts the test; the glob is appended to `BBFILES` when the collection is in
`BBFILE_COLLECTIONS` (or, inverted, when it is not). `collect_bbfiles` then treats it as
any other `BBFILES` glob. The first release with `BBFILES_DYNAMIC` is BitBake 1.36
(`04f8bd50a`, 2017, `git describe --contains`: `1.35.0~73`), the `!` form came with
`bfd729cfe` (2020, `1.48.0~144`); both are in `lib/bb/cookerdata.py` on branch `2.0`
(Kirkstone), so every supported release has them and no `Feature` gates them. A word with
an empty collection (`:glob`) makes `l[0]` raise in BitBake. sous-chef (w6,
`resolve::collect` / `resolve::bbfiles_dynamic`, used by `resolve::recipe_files` and so by
the index): the value is read from the datastore discovery builds when it reads the layer
confs (`workspace::layers::read_bbfiles_dynamic`, w7: `bblayers.conf`, then each
`layer.conf` in `BBLAYERS` order with the files it includes, `${LAYERDIR}` replaced after
each file as `expandVarref` does, every operator, override-qualified names and
`:append` / `:prepend` / `:remove` with their conditions, as the `OVERRIDES` known at that
point select them), so it is the value BitBake sees after all layer confs; each word is
attributed to the layer after whose `layer.conf` it first appeared. An active entry's glob
is added to the globs, sorted by that layer's priority like the static ones. A word without
`:` is BitBake's fatal error and makes discovery fail with BitBake's message ("BBFILES_DYNAMIC
entries must be of the form {!}<collection name>:<filename pattern>, not:" and the words,
one per line, plus the files that set them), so `status` shows it as the startup error and
`audit` stops on it; a word with an empty collection name fails discovery too. A word holding
python (`${@...}`), or whose collection or glob still holds a `${...}` (BitBake expands
`BBFILES` again later with the whole configuration), is left out and listed: `layers
show=appends` and the audit report's layer-structure notes name it. The index marks a file only an inactive entry matches
`files.not_collected = 'dynamic'`; an active entry's files get `bbappend` edges, are
evaluated with their recipe, linted, and `org/append-no-match` sees a dangling one.
`layers show=appends` reads the index.
The value of `BBFILES` itself: BitBake adds each active glob with `data.appendVar("BBFILES",
" " + glob)`, a `:append`, so it stays behind what `local.conf` adds later. The replay does the
same after the last `layer.conf` (`replay::bbfiles_dynamic`, `OpKind::BbfilesDynamic`, `op`
`dynamic` in `var`'s history, at the `BBFILES_DYNAMIC` statement). When an entry's condition
holds python or an unknown variable, or `BBFILE_COLLECTIONS` is not certain, nothing is added and
`BBFILES` is marked uncertain because of it.

**A `.bb` or `.bbappend` that no `BBFILES` glob matches** (BitBake 2.18.0 `lib/bb/cooker.py`): BitBake knows only the files `collect_bbfiles`
returns; recipe names, providers (`bb.providers` over the parsed recipes) and
`get_file_appends` all start from that list, so such a `.bb` is never a recipe for a name
(`bitbake -e example` for OE-core's `meta/lib/bblayers/templates/example.bb`: "Nothing
PROVIDES 'example'") and such a `.bbappend` applies to nothing. `matchFiles`, used for
`bitbake -b <file>`, takes any existing path (`os.stat(bf)` succeeds: `return [bf]`), so a
file named directly is still parsed, with the collected appends only. sous-chef keeps the
file in the index (`item`, `search`, `layers` show it) and marks it
(`files.not_collected = 'bbfiles'`, set with the edges from `resolve::recipe_files`);
`query::find_recipes`, `recipe_names_like`, `files_providing` and
`providers::recipes_using` leave it out, it takes part in no `bbappend` edge, and an
evaluation addressed to it by path (`layer:path`) adds the note "not matched by any layer's
BBFILES" (`ReplayNotes::target_notes`). A file a static `BBMASK` masks is `not_collected =
'bbmask'` (w6), one only an inactive `BBFILES_DYNAMIC` entry matches `dynamic`. The
`item` and `search` tools add the same note for a hit in such a file, and
`query::files_in_layer_in(.., FileSet::COLLECTED)` lists a layer's files without them. Lint
(w6) runs no file- or recipe-scope rule on such a file and reports it once
(`query::uncollected_recipe_files`; `org/recipe-path` for a `.bb`, `org/layer-conf` for a
`.bbappend`).

### Data files

Checked in BitBake 2.18.0 (`lib/bb/cookerdata.py` `parseConfigurationFiles`,
`parse/parse_py/ConfHandler.py` `include_single_file`, `parse/parse_py/BBHandler.py`
`inherit`, `lib/bb/cooker.py` `collect_bbfiles`): BitBake parses a `.conf` only when the configuration reaches it
(`bblayers.conf`, each layer's `conf/layer.conf`, `conf/bitbake.conf` on `BBPATH`, and what
those include), an `.inc` only when a `require` / `include` names it, a `.bbclass` only from
`classes-<type>/` or `classes/` along `BBPATH` (or by absolute path), and a `.bb` /
`.bbappend` only when `BBFILES` collects it. Nothing else in a layer is metadata: OE-core
ships about 35 `.conf` files that recipes install (`wpa-supplicant/wpa-supplicant/wpa_supplicant.conf`,
`busybox/files/mdev.conf`, the systemd drop-ins), `files/wic/common.wks.inc` (a wic
kickstart include) and `conf/ccache.conf` (ccache's own configuration, used as
`CCACHE_CONFIGPATH`). sous-chef cannot know without evaluating which files a dynamic
reference reaches, so it decides by place and by the index's edges, keeping a file when in
doubt (`index/scan.rs` `mark_data`): a `.conf` / `.inc` / `.bbclass` is metadata when it is
in the layer's `conf/` tree, is a class under a `classes*/` directory, is the target of a
resolved `include` / `require` / `include_all` / `inherit` edge, or could be the target of
an unresolved one (the reference's path, `${...}` standing for any text within a component,
ends the file's path; a bare name only next to the including file or at a layer root; a
reference that is all `${...}` matches nothing); a `.conf` in `conf/` is metadata unless
it is none of the files BitBake and OE-core read by convention **and** it has a line
BitBake's configuration parser rejects (w6, `scan.rs` `conventional_conf`: BitBake 2.18.0
`cookerdata.py` `parseConfigurationFiles` reads `conf/bblayers.conf`, every
`conf/layer.conf` and `conf/bitbake.conf`; OE-core's `bitbake.conf`, Wrynose lines
813-833, includes `conf/site.conf`, `auto.conf`, `toolcfg.conf`, `local.conf`, and by
pattern `conf/multiconfig/`, `conf/machine/`, `conf/machine-sdk/`, `conf/distro/`, and
`conf/fragments/` through `addfragments`; `conf/templates/` holds build templates; "rejects":
an unparsed line, a function, `inherit`, `addtask`, `deltask`, `addhandler` or
`EXPORT_FUNCTIONS`, which `ConfHandler.feeder` does not accept), in which case it is data
(a `.conf` that parses cleanly stays metadata: it may be included in a way the index cannot
see); otherwise it is **data** when it is under a
directory a recipe takes files from (`files/`, `<pn>/` or `<pn>-<pv>/` next to a `.bb` /
`.bbappend` of that name, `FILESPATH`'s defaults) or under `files/`, `lib/`, `scripts/` or
`wic/`, or when it does not parse where no reference could reach it (below); anything else
stays metadata. A data file is indexed and marked
(`files.not_collected = 'data'`): `item` shows it with a note, `search` (every mode) and the
file listings (`all_files`, `files_by_kind`, `files_in_layer`; lint's file list) leave it out
unless `FileSet::ALL` is asked for, and the replay still reads it if an evaluation reaches it.
The marks are recomputed with the edges, and with one file's edges on `refresh_file`.
`conf/ccache.conf` (ccache's `key = value` syntax, unparsed lines for BitBake, referenced only
through `CCACHE_CONFIGPATH`) is data since w6: `hygiene/parse-error` with `--all` on the
live workspace went from 3 to 0 (422 before the data-file rule).

Since lint-dynamic-data (checked in BitBake 2.18.0, `cooker.py` `collect_bbfiles`,
`find_bbfiles`; `cookerdata.py` `parseConfigurationFiles` lines 435-450;
`parse/parse_py/ConfHandler.py` `include_single_file`; OE-core `base.bbclass` line 75):

- **A recipe's files directories are data whether BitBake collects the recipe or not.**
  `collect_bbfiles` globs only the words of `BBFILES` and keeps only names ending in `.bb`
  and `.bbappend` (anything else: "skipping %s: unknown file extension"); a
  `BBFILES_DYNAMIC` entry `<collection>:<glob>` (or `!<collection>:<glob>`) is appended to
  `BBFILES` only when its collection is in `BBFILE_COLLECTIONS` (absent, for `!`). So a
  recipe under `dynamic-layers/<x>/` whose collection is absent is not parsed at all, and
  nothing reads the files beside it as metadata: they are what its `FILESPATH`
  (`${FILE_DIRNAME}/${BP}`, `${FILE_DIRNAME}/${BPN}`, `${FILE_DIRNAME}/files`, with
  `FILESOVERRIDES` subdirectories) would fetch with `file://` if it were. Until
  lint-dynamic-data `mark_data` took the recipe directories only from collected recipes,
  so `meta-oe/dynamic-layers/meta-python/recipes-connectivity/lirc/lirc/lircd.conf` and
  three other such files were linted as configuration: 369 `hygiene/parse-error` errors on
  Scarthgap, 365 on Kirkstone, all false.
- **`include` / `require` of a relative name** is searched in the including file's
  directory first, then along `BBPATH` (`include_single_file`: `bbpath = dname + ":" +
  BBPATH`, `bb.utils.which`), so a relative path with directories (`include sub/x.inc`) is
  found below the includer too. sous-chef cannot expand a reference with no literal text
  (`include ${@bb.utils.contains('PACKAGECONFIG', 'perl', 'perf-perl.inc', '', d)}` in
  OE-core's `perf.bb`, `require ${QEMU_TFA_REQUIRE}` in meta-arm), so a file in or below
  such a file's directory is never taken for data because it does not parse. The
  `.conf` / `.inc` / `.bbclass` files the index leaves as metadata with no reference, no
  metadata place and no data directory, measured before this rule: 2 on Scarthgap, 2 on
  Kirkstone, 11 on Wrynose, all `.inc`, all parsing cleanly. 12 are reached by such a
  reference in their own directory (`perf-perl.inc`; meta-arm's `*-secureboot.inc`,
  `systemd-efi.inc`, `arm-ffa-transport.inc` through `require ${FFA_TRANSPORT_INCLUDE}`,
  `libts-udev.inc`, `u-boot-uefi-http-boot.inc`, the two
  `trusted-firmware-a-qemuarm*-secureboot.inc` through `require ${QEMU_TFA_REQUIRE}`);
  meta-oe's `recipes-kernel/linux/linux.inc` (Scarthgap, Kirkstone) is for other layers to
  `require recipes-kernel/linux/linux.inc` along `BBPATH`, and meta-arm's
  `u-boot-uefi-capsule-update.inc` is named by nothing (`u-boot-uefi-secureboot.inc`
  requires `u-boot-capsule-update.inc`).
- **A file no reference can reach that does not parse is data**: outside `conf/` (which
  has its own rule, above), a `.conf` with a line `ConfHandler.feeder` rejects, or an
  `.inc` / `.bbclass` with an unparsed line, that is not at a layer root (a bare name is
  searched along `BBPATH`) and not in or below the directory of a file with a reference
  sous-chef cannot expand. It is a file of another tool, not BitBake metadata, and is not
  linted. A file there that parses stays metadata (an `.inc` not yet required, which
  `org/inc-unused` reports). Not covered: a file reached only by a reference with no
  literal text that resolves along `BBPATH` into another directory, or only from a layer
  outside the workspace (meta-oe's `linux.inc`), is taken for data when it has an unparsed
  line (a missed error, never a false one).

## Layers

`conf/bblayers.conf` in the build directory sets `BBLAYERS` (a whitespace-separated list of
layer roots; continuation lines and `${TOPDIR}`-style variables are common).

Each layer has `conf/layer.conf`. `${LAYERDIR}` is the layer root. Relevant variables (these
legitimately use `_<collection>` suffixes):

| Variable | Meaning |
|---|---|
| `BBFILE_COLLECTIONS` | Collection name(s) added by this layer |
| `BBFILE_PATTERN_<c>` | Regex identifying the layer's files |
| `BBFILE_PRIORITY_<c>` | Layer priority; higher wins |
| `LAYERDEPENDS_<c>` | Collections this layer needs |
| `LAYERSERIES_COMPAT_<c>` | Release names it supports |
| `LAYERVERSION_<c>` | Version |
| `BBFILES` | Globs for recipes and appends |

Layer priority decides which recipe wins when two layers provide the same `PN` and version,
and the order in which bbappends are applied (lower priority first, so the highest priority
layer has the last word; see "Recipes, bbappends and data files"; `multi_finalize` parses
`__BBAPPEND` in `get_file_appends` order). Confirmed against `bitbake-layers show-appends`
on the live environment (BitBake 2.18.0, yocto-kiss kas build): the same recipes get the
same bbappends in the same order, ties sorted as strings. Priorities match `bitbake-layers
show-layers`, which in 2.18 names each layer by its **collection** (`core`,
`arm-toolchain`), not its directory; sous-chef names layers by directory.

Checked against BitBake master (2026-11) (`lib/bb/cookerdata.py`, `cooker.py`,
`parse/ast.py`):

- **Finding `bblayers.conf`:** `findConfigFile` looks in `$BBPATH/conf/` first, then walks up
  from the working directory, stopping before `/`. `TOPDIR` is the directory that contains
  `conf/bblayers.conf`. (sous-chef does not consult the `BBPATH` environment variable, and
  does check `/`.)
- **`BBLAYERS` entries:** the value is expanded and split on whitespace; a trailing `/` is
  stripped; entries are not passed through realpath. A missing directory is fatal, and so is
  an empty `BBLAYERS`.
- **`LAYERDIR`:** set per layer; after each `layer.conf` every `${LAYERDIR}` reference in the
  datastore is replaced (`expandVarref`). One datastore is shared by all layer confs.
- **Priority:** `BBFILE_PRIORITY_<c>` must be an integer. An unset or `0` priority becomes
  the highest priority among the layer's dependencies plus one, starting from the lowest
  explicit priority. `LAYERDEPENDS` uses the `explode_dep_versions2` format.

**Layer validation** (checked in `lib/bb/cookerdata.py` `parseConfigurationFiles` and
`lib/bb/cooker.py` `handleCollections`, master and branches `2.0` and `2.8`, which agree, and
2.18.0 for the compat checks):

- `LAYERSERIES_COMPAT_<c>` not set: a warning on every run ("should set
  LAYERSERIES_COMPAT_<c>"); the layer is accepted.
- `LAYERSERIES_COMPAT_<c>` with no name in common with `LAYERSERIES_CORENAMES`: fatal
  ("Layer <c> is not compatible with the core layer"). Only names are compared.
- **A copied `LAYERSERIES_COMPAT`** (`LAYERSERIES_COMPAT_x = "${LAYERSERIES_COMPAT_core}"`):
  BitBake 2.4 (Mickledore) and later delete each `LAYERSERIES_COMPAT_<c>` right after its
  layer's `layer.conf` and set them again only after the last layer (`cookerdata.py`,
  commit `6709aedcc` "cookerdata: Ensure layers use LAYERSERIES_COMPAT fairly", 2022-12-01;
  present on branches `2.4`, `2.8` and `2.18`; in 2.18.0 `cookerdata.py:415-433`), so the
  referenced variable has been deleted (or is not set yet, for a later layer) when the copy
  is expanded. An undefined reference is left as written by expansion (`data_smart.py`
  `VariableParse.var_sub`), so the copy expands to the literal `${LAYERSERIES_COMPAT_core}`,
  names no release, and BitBake stops with "Layer x is not compatible with the core layer
  which only supports these series: ..." (or "No core layer found to work with layer 'x'"
  without one; `cookerdata.py:462-464` in 2.18.0). BitBake 2.0 (Kirkstone) and 2.2
  (Langdale) delete nothing and read the expanded value after all layers, so the copy is
  accepted there. The check is in `cookerdata.py`, not `cooker.py`. `org/layer-conf`
  reports the copy as an error, and as a warning when the workspace release is Kirkstone or
  Langdale.
- The same collection added by two layers: fatal ("Found duplicated BBFILE_COLLECTIONS").
- A `LAYERDEPENDS_<c>` entry that no layer adds: an error that stops BitBake ("depends on
  layer '<d>', but this layer is not enabled in your configuration").

The replay does not reproduce these checks (it never stops on them); `org/layer-conf`
reports them.

**What the `BBLAYERS` order decides** (checked against BitBake master `5495a54`
`lib/bb/cookerdata.py` `parseConfigurationFiles` and `lib/bb/cooker.py`
`handleCollections`):

- Dependencies need not be listed first. `LAYERDEPENDS_<c>` (and `LAYERRECOMMENDS_<c>`) are
  checked in `handleCollections` against the whole `BBFILE_COLLECTIONS` list (`dep in
  collection_list`), after every `layer.conf` was read; a version constraint is compared with
  `LAYERVERSION_<dep>`. Priorities come from `BBFILE_PRIORITY_<c>` or, when unset, from the
  dependencies' priorities (`calc_layer_priority`), never from the position.
- The layer confs are parsed in `BBLAYERS` order into one datastore, so the order is the
  order of `BBPATH .= ":${LAYERDIR}"`, and `BBPATH` decides which file an `include` /
  `require`, an `inherit` and a conf lookup (`conf/machine/...`, `conf/distro/...`) find
  first (see "Finding files"). That is the only effect sous-chef reports
  (`layers show=compat`, `order` rows).
- `LAYERSERIES_CORENAMES` is taken from the first `layer.conf` (in `BBLAYERS` order) after
  which it is set, then deleted; `LAYERSERIES_COMPAT_<c>` of each collection the layer adds
  is read and deleted right after that layer's `layer.conf`, and every compat check runs
  after the last layer.

## Parse order

Configuration, once:

1. `conf/bblayers.conf`
2. every layer's `conf/layer.conf`, in `BBLAYERS` order
3. `conf/bitbake.conf` (found on `BBPATH`), which itself includes, in the order written in
   that file: `conf/site.conf`, `conf/auto.conf`, `conf/toolcfg.conf` (Wrynose),
   `conf/local.conf`, the `addfragments` directive (Walnascar and later; see "Configuration
   fragments"), `conf/multiconfig/${BB_CURRENT_MC}.conf` (in a multiconfig only on
   Wrynose; see "Multiconfig"), the machine conf `conf/machine/${MACHINE}.conf`, the distro conf
   `conf/distro/${DISTRO}.conf`, and others.
   **Follow the includes as written; do not hard-code the list.**
4. classes named in `INHERIT`, plus `base.bbclass`

Then for each recipe, on top of a copy of the configuration:

5. the `.bb`, statement by statement, following `require` / `include` / `inherit` at the
   point where they appear
6. each matching `.bbappend`, in layer priority order
7. deferred inherits, anonymous python (not evaluated by us), then finalisation

### Three parse details (checked in x7)

Verified in BitBake on the yocto-kiss checkout (Wrynose, `bitbake/lib/bb/parse/`):

- **`EXPORT_FUNCTIONS` copies the `python` flag when its line is evaluated.**
  `ast.ExportFuncsNode.eval` runs, like every statement, in parse order; for each name `f`
  it copies the `func` and `python` flags of `<class>_f` to `f` (`for flag in ["func",
  "python"]: if data.getVarFlag(calledfunc, flag, False): data.setVarFlag(func, ...)`) and
  writes the stub `bb.build.exec_func('<class>_f', d)` if `<class>_f` is python, else a
  shell call. So `<class>_f` must be defined before the `EXPORT_FUNCTIONS` line, or the
  stub of a python function is written as a shell call (`org/class-export-functions`'s fix
  puts the line after the function). A recipe's own `f` is kept: the node skips a name whose
  value is set and is not its own stub (`if basevar and sentinel not in basevar: continue`).
- **`include` and `require` differ only when the file is missing.** `ast.IncludeNode.eval`
  calls `ConfHandler.include` with `error_out` `"include required"` for `require` and `False`
  for `include`; `include_single_file` resolves and parses the file the same way for both
  and looks at `error_out` only when parsing raises `ENOENT` ("Could not include required
  file ..."; `include` logs at debug level and goes on). A found file is read identically.
- **Under `:=`, `PN` comes from `FILE`, which is the file being parsed.** OE-core's
  `bitbake.conf:243` sets `PN = "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[0]
  or 'defaultpkgname'}"`. `BBHandler.handle` sets `FILE` to the file it evaluates (also an
  included `.inc`, not a `.bbclass`) and restores the old value afterwards; bbappends are
  parsed by `ast.py` with `BBHandler.handle(append, d, True)` after the recipe. An immediate
  expansion (`:=`) therefore sees `PN` from the bbappend's name inside a bbappend
  (`foo_%.bbappend` gives `foo`) and `defaultpkgname` inside an `.inc` (`vars_from_file`
  returns nothing for a name not ending in `.bb` / `.bbappend`); a lazy `=` sees the
  recipe's.

### Replay

Checked against BitBake `master` 2026-11 (`lib/bb/cookerdata.py` `parseConfigurationFiles`,
`_parse_recipe`; `lib/bb/cooker.py` `collect_bbfiles`, `get_file_appends`,
`CookerCollectFiles.get_layername`; `parse/parse_py/ConfHandler.py` `handle`,
`include_single_file`; `parse/parse_py/BBHandler.py` `handle`, `inherit`; `parse/ast.py`
`MethodNode`, `PythonMethodNode`, `ExportFuncsNode`, `multi_finalize`, `finalize`;
`data_smart.py` `expandVarref`) and OE-Core `master` (`meta/conf/bitbake.conf`,
`meta/classes-global/base.bbclass`). This is what `src/eval/replay.rs` reproduces:

- **`BBPATH`** starts as the build directory, as BitBake's does from the environment (see
  "Finding files").
- **Configuration order.** `TOPDIR` = the directory above `conf/bblayers.conf`; parse
  `bblayers.conf`; for each `BBLAYERS` entry (trailing `/` stripped, *not* normalised): set
  `LAYERDIR` and `LAYERDIR_RE` (`re.escape`), parse `<layer>/conf/layer.conf`, then
  `expandVarref('LAYERDIR')` and `expandVarref('LAYERDIR_RE')` (every variable whose
  unexpanded finalised value contains `${LAYERDIR}` gets it replaced and is stored again with a
  plain `setVar`); after the last layer both are deleted. Then `conf/bitbake.conf`, found
  along `BBPATH` only, its includes followed as written. Then the classes
  `["base"] + INHERIT.split()`, **`base` first**, each through `BBHandler.inherit` with
  `__bbclasstype = "global"`. (Also done by BitBake and not reproduced: `LAYERSERIES_COMPAT_*`
  and `LAYERSERIES_CORENAMES` are deleted and set again in sorted form;
  the duplicate-`BBPATH` check.)
- **`FILE`.** ConfHandler sets `FILE` to every `.conf` it parses and restores the previous
  value afterwards if there was one. BBHandler sets it to every `.bb`, `.inc` and `.bbappend`
  (not `.bbclass`) and restores it afterwards when parsed as an include; the top-level
  recipe is parsed with `include == 0` and leaves `FILE` set to the recipe.
- **`PN`, `PV`, `BPN`, `THISDIR`, `FILE_DIRNAME`** are python in OE-Core:
  `PN` / `PV` = `bb.parse.vars_from_file(FILE)` parts 0 / 1, else `defaultpkgname` / `1.0`
  (`vars_from_file` only splits names ending in `.bb` / `.bbappend`, so inside a `.inc` `PN`
  is `defaultpkgname`, and inside `hello_%.bbappend` `PV` is `%`); `BPN` =
  `oe.utils.prune_suffix(PN, SPECIAL_PKGSUFFIX)` (then `MLPREFIX` stripped);
  `FILE_DIRNAME` (bitbake.conf) and `THISDIR` (base.bbclass, "only works properly with
  immediate expansion") = `dirname(FILE)`. `BP = "${BPN}-${PV}"` is plain text.
  **`PR`** on Kirkstone, Langdale and Mickledore is python too: `PR =
  "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[2] or 'r0'}"` (part 2 of the file
  name, BitBake 2.0 pads the parts with `None`); from Nanbield on `PR = "r0"` (OE-core
  `bitbake.conf` on those branches). The replay computes it the same way, only for that exact
  text (acc-releases).
- **`FILE_LAYERNAME`** does not exist before BitBake 2.6 (`Feature::FileLayerName`):
  BitBake 2.0's `_parse_recipe` sets only `__BBMULTICONFIG`, Kirkstone's `bitbake.conf` has
  no `FILE_LAYERNAME` and its `OVERRIDES` no `layer-` entry; added by `7090a14b0` "cooker:
  Add FILE_LAYERNAME variable" (branches `2.6` and later). From then on:
- **`FILE_LAYERNAME`** is set with `setVar` before the recipe is parsed (so it beats
  OE-Core's `FILE_LAYERNAME ??= "config"`). Its value is the **collection name** (not the
  layer directory name) of the first `BBFILE_PATTERN_<c>` regex that matches the recipe path
  (`re.match`), patterns tried in reverse lexical order of their text. Live (BitBake
  2.18.0): `bitbake -e curl` shows `set cookerdata.py:513 [_parse_recipe] "core"` after
  the `??= "config"` default. For a `BBCLASSEXTEND` variant (`bitbake -e curl-native`) the
  same line sets `"None"`: no pattern matches the `virtual:native:` file name, the variable
  is printed without a `FILE_LAYERNAME=` line, and that variant's `OVERRIDES` contains a
  literal `layer-${FILE_LAYERNAME}`.
- **bbappends** are parsed after the whole `.bb` (`multi_finalize`, in `__BBAPPEND` order
  = `get_file_appends` = `BBFILES` collection order: lowest layer priority first), each with
  BBHandler as an include. Confirmed in the source, and against `bitbake-layers
  show-appends` on the live environment (see "Finding files" for the string sort of ties).
- **Finalisation** (`ast.finalize`): deferred inherits (`__BBDEFINHERITS`, first in first
  out, including ones added meanwhile), event handler registration, `expandKeys`, then
  anonymous python (`runAnonFuncs`), then `handleVirtRecipeProviders` (BitBake 2.12 and
  later), then task processing (`bb.build.add_tasks`).
- **Recipe virtual providers** (BitBake 2.18.0
  `lib/bb/parse/ast.py` `handleVirtRecipeProviders`, called from `finalize` right after
  `runAnonFuncs` and before `add_tasks`; present on branches `2.12`, `2.16`, `2.18`, absent
  on `2.10`; added by `fb119c788`, 2025-01-21): `depends = (getVar("DEPENDS") or
  "").split()`, `virtprovs = (getVar("BB_RECIPE_VIRTUAL_PROVIDERS") or "").split()`; every
  word of `depends` that is in `virtprovs` becomes `getVar("PREFERRED_PROVIDER_" + word)`
  (empty or unset: `bb.fatal("Error, recipe virtual provider PREFERRED_PROVIDER_%s not
  set")`); then `setVar("DEPENDS", " ".join(newdeps))`, a plain post-parse `setVar`, so the
  `:append` / `:prepend` / `:remove` lists and the active override variants are dropped
  and the words are joined with single spaces. The same is done to the recipe part of each
  `r:t` entry of the `depends` flag of every task in `__BBTASKS`. Only `DEPENDS` and the
  task `depends` flags change (not `RDEPENDS`, not `PROVIDES`). OE-core (Wrynose) sets
  `BB_RECIPE_VIRTUAL_PROVIDERS` to the cross toolchain virtuals (`virtual/cross-cc
  virtual/cross-c++ virtual/cross-binutils` and the `nativesdk-` ones), whose
  `PREFERRED_PROVIDER_*` are per `TARGET_ARCH`. sous-chef (`replay::virtual_recipe_providers`,
  `Feature::RecipeVirtualProviders`) does the `DEPENDS` part after `expand_keys` (it does not
  run anonymous python, so the rewrite sees `DEPENDS` without what python would add, and
  the value stays flagged when it was): the new value is stored by `DataStore::rewrite`,
  recorded in the history as an operation of its own kind (`OpKind::VirtualProviderRewrite`,
  op `rewrite` in the `var` tool), not as an assignment: it points at the
  `PREFERRED_PROVIDER_*` assignment used (or the recipe when none has a location), it is
  `Applied`, and the operations that made the old value keep the status they had just
  before the rewrite (they are what was rewritten, not shadowed). A note names each
  rewritten word (`ReplayNotes::var_notes`). A missing provider is a reference issue
  (`RefProblem::Fatal`) and the word is kept.

  Read again for w8 (BitBake 2.18.0, `lib/bb/parse/ast.py` `handleVirtRecipeProviders`
  lines 494-515, called from `finalize` with `tasklist = d.getVar('__BBTASKS', False) or
  []`): the `setVar("DEPENDS", " ".join(newdeps))` runs **always**, so with no word
  replaced the value is still stored with its words joined by single spaces, and an unset
  `DEPENDS` becomes `""`; an unset `BB_RECIPE_VIRTUAL_PROVIDERS` is an empty list (`or
  ""`). For **each task in `__BBTASKS`**: `taskdeps = (d.getVarFlag(task, "depends") or
  "").split()` (expanded), each entry `r, t = entry.split(":")` (an entry without exactly
  one `:` raises `ValueError`, which fails the parse), `r` in the list becomes
  `d.getVar("PREFERRED_PROVIDER_" + r)` with **no** check (unset gives the text `None`, so
  `None:do_x`; only `DEPENDS` has the `bb.fatal`), and `d.setVarFlag(task, "depends", "
  ".join(remapped))` runs for every task, also one without the flag (it gets `""`). Nothing
  else is rewritten (not `RDEPENDS`, `PROVIDES`, `RRECOMMENDS`, or the `depends` flag of a
  name that is not in `__BBTASKS`). `__BBTASKS` is built by `bb.build.addtask` (from
  `AddTaskNode.eval`: the names are **not** expanded, `ensure_task_prefix` adds `do_`, a
  task already listed is not added again) and `bb.build.deltask` (`DelTaskNode.eval`
  expands the names; the task is removed).

  sous-chef (w8): the replay keeps `__BBTASKS` from `addtask` / `deltask` statements
  (`DataStore::tasks`; tasks anonymous python adds are not seen). `DEPENDS` is stored again
  with single spaces when that changes a certain value (an uncertain one is left flagged),
  and set to `""` when unset, each as an `OpKind::VirtualProviderRewrite` operation at the
  recipe with a note. Each task's `depends` flag is rewritten as above when its value is
  certain and the text changes, recorded as a `VirtualProviderRewrite` operation on the flag
  (at the `PREFERRED_PROVIDER_*` assignment used, else the recipe) with a note under the
  task's name; an entry without one `:` is a `RefProblem::Fatal` issue and that flag is
  left alone. Not reproduced: the `""` BitBake stores on a task without the flag (readers
  treat unset and empty alike).
- **Inherit** (`BBHandler.inherit`): the argument is expanded and split; a word listed in
  `BB_DEFER_BBCLASSES` is deferred (unless already deferred); a class file in
  `__inherit_cache` is not parsed again. Not found is a parse error.
- **Which handler parses an included file, and the class type** (BitBake 2.18.0
  `lib/bb/parse/__init__.py` `handle`: the first handler whose `supports` accepts the
  name; `BBHandler.supports` = `.bb`, `.bbclass`, `.inc`; `ConfHandler.supports` =
  `.conf`; `BBHandler.inherit` reads `d.getVar("__bbclasstype", False)`; `cookerdata.py`
  sets it to `"global"` on the base datastore before the configuration is parsed and to
  `"recipe"` on each multiconfig datastore after it): an `.inc` is always parsed by
  BBHandler, whoever includes it, so its `inherit` works, and searches `classes-global/`
  then `classes/` when the `.inc` is reached during the configuration (from a `.conf`, a
  layer conf, a global class), `classes-recipe/` then `classes/` during a recipe. A `.conf`
  is parsed by ConfHandler, whose `feeder` has no `inherit` / `inherit_defer` (an
  "unparsed line" `ParseError`). sous-chef: the replay's class type is per pass (`global`
  in the configuration pass, recipe in the recipe pass), which is exactly this; (w8) an
  `inherit` in a `.conf` is a `RefProblem::Fatal` issue and is not followed. (w9) The
  index, which resolves without evaluating, gets the same rule from the include edges
  (`index/scan.rs` `insert_inc_inherit_edges`): an `inherit` in an `.inc` is searched in
  global context when a `.conf` or a `classes-global/` class reaches the `.inc` through any
  chain of `require` / `include` / `include_all`, in recipe context when a recipe, a
  bbappend or a `classes-recipe/` class does, in both (`edges.context` saying which search
  found the class, as for a class in `classes/`) when both do or a `classes/` class does, and
  in recipe context when nothing does. An `inherit` in a `.conf` gets no index edge;
  `hygiene/parse-error` reports the line.
- **When a deferred inherit's argument is expanded** (BitBake
  2.18.0 `lib/bb/parse/parse_py/BBHandler.py` `inherit_defer` and `inherit`, `lib/bb/parse/ast.py`
  `InheritDeferredNode.eval` and `finalize`): `inherit_defer` stores the argument **as
  written** (`(expression, fn, lineno)` appended to `__BBDEFINHERITS`); `finalize` pops the
  entries in order and calls `inherit(..., deferred=True)`, which does `d.expand(files)` then,
  with the recipe and its bbappends fully parsed, so `${TOOLCHAIN}` is read with the recipe's
  own value (`kernel-arch.bbclass` sets `TOOLCHAIN = "gcc"`) and `getVar` semantics
  (override variants, `:append`). A word with `/` is a path under the class directories:
  `toolchain/gcc` is `classes-<type>/toolchain/gcc.bbclass` or `classes/toolchain/gcc.bbclass`
  along `BBPATH`, as for any name without `.bbclass`. OE-core Wrynose `base.bbclass:22-36`:
  `PREFERRED_TOOLCHAIN = "${PREFERRED_TOOLCHAIN_TARGET}"` with `:class-native`,
  `:class-cross`, `:class-crosssdk`, `:class-nativesdk` variants, `TOOLCHAIN ??=
  "${PREFERRED_TOOLCHAIN}"`, `inherit_defer toolchain/${TOOLCHAIN}`; `classes/toolchain/gcc.bbclass`
  sets `TCOVERRIDE = "toolchain-gcc"`, which `OVERRIDES` (`bitbake.conf:800`) references.
  So when BitBake expands `${TOOLCHAIN}`, `TCOVERRIDE` is still unset and `OVERRIDES` holds
  the literal `${TCOVERRIDE}` (no `class-*` override can come from it).
  
  sous-chef (`Replay::expand_ref`): a reference is refused (recorded in `references`) only
  when the expanded text itself still holds `${@...}` or an undefined `${VAR}`: then the file
  is not known. When the text is complete but the value is flagged (an override variant was
  judged inactive while `OVERRIDES` holds python or unresolved names, or a variable python
  may change), the file is read, the reference is recorded in
  `ReplayNotes::uncertain_references`, and every variable the files read under it change is
  flagged `unevaluated_python` (`ReplayNotes::uncertain_vars`; unresolved names go to
  `unresolved_vars`). An unresolved name that the file itself sets (`TCOVERRIDE`) is dropped
  from that uncertainty, because it was unset when BitBake expanded the argument too; if
  nothing else is uncertain the reference counts as exact. Not covered: variables only
  another candidate (`toolchain/clang`) would have set are not flagged.
- **Include** (`include_single_file`): skipped only when the written name equals the
  including file's path text, so `require self.inc` inside `self.inc` recurses (BitBake
  fails eventually).
- **Functions** (`MethodNode.eval`): stored with `setVar(name, body, parsing=True)`, so
  override syntax in the name applies; if the name already has a value its `python` and
  `fakeroot` flags are cleared first; then flags `python`, `fakeroot`, `func`, `filename`,
  `lineno`. Anonymous python becomes `__anon_<line>_<file with /.+-@%&~ replaced by _>`
  and is appended to `__BBANONFUNCS`. A top-level `def` (`PythonMethodNode`) only sets the
  `func` and `python` flags; its body goes to the method pool, not the datastore.
- **`EXPORT_FUNCTIONS`** (`ExportFuncsNode`) in class `c`: for each `f`, skipped if `f`
  already has a value that is not an earlier stub; otherwise `f` gets the `func` / `python`
  flags of `c_f`, `c_f` gets `f`'s `dirs` / `cleandirs` / `fakeroot`, and `f` becomes a stub
  calling `c_f`. A later class's stub replaces an earlier one.
- **No machine at all.** When neither the configuration (including fragments and, in a
  kas project without a build directory, the kas defaults, see "kas") nor the caller sets
  `MACHINE`, the evaluation carries the note "no MACHINE is set ... machine-specific values
  are not applied" (`ReplayNotes::target_notes`, printed by `var`, `overrides`, `deps` and
  the evaluated `recipe` views).

`LAYERDIR` is the `BBLAYERS` word itself, with only a trailing `/` removed (`cookerdata.py`):
symlinks and `..` stay, and so they do in `FILE`, `THISDIR`, `FILESPATH` and the paths `BBMASK`
is searched in. sous-chef keeps that text for values (`Layer::written`) and finds files under
the resolved root (`Workspace::real_path`). A relative `BBLAYERS` word gives the resolved root.

sous-chef differences (in `replay.rs`): `expandVarref` is done by replacing the reference inside each stored piece
(value, `??=` default, `:append` / `:prepend` / `:remove` texts) rather than folding the
appends into the value; final values are the same except where an override variant would
have been detached. `PN`, `PV`, `BPN`, `FILE_DIRNAME` and `THISDIR` are computed as above
only in the recipe pass and only while their stored value is python or absent (the python
is assumed to be OE-Core's); `BP` is set to `${BPN}-${PV}` when absent. Target `MACHINE` /
`DISTRO` are set before `bblayers.conf` and again after every configuration assignment to
them. A function's stored value is a pointer per piece instead of the body. A reference
whose expanded text still needs python or an undefined variable is not followed (one whose
text is complete but whose value is uncertain is followed and flagged, see above; BitBake would expand the
python, or look for a file with `${X}` in its name) and is recorded; `include` of a missing
file is silent, as in BitBake; a missing `require` / class and an include cycle are recorded
instead of failing the parse; so is an `inherit_defer` on a release without it (see
"Directives"), which BitBake rejects as an unparsed line. `addtask`, `deltask` and `addhandler` do not change values and
are not replayed. Anonymous python and event handlers are never run; the variables an
anonymous function changes by a literal name are flagged `unevaluated_python` (w10: the
handlers of the class-extension classes are the exception, see the next section).

### Class-extended variants (`BBCLASSEXTEND`)

Read for w10 in BitBake 2.18.0 (`lib/bb/parse/ast.py` `multi_finalize`, `_create_variants`,
`finalize`; `lib/bb/parse/parse_py/BBHandler.py` `inherit_defer`; `lib/bb/cache.py`
`realfn2virtual`, `virtualfn2realfn`; `lib/bb/cookerdata.py` `_parse_recipe`,
`parseRecipeVariants`; `lib/bb/cooker.py` `buildFile`, `CookerParser`,
`calc_bbfile_priority`; `lib/bb/data.py` `inherits_class`; `lib/bb/data_smart.py` `setVar`),
the release branches `2.0`, `2.6`, `2.8`, `2.10`, `2.12`, `2.16`, and OE-core Wrynose
`33a6bd6cc8` (`classes-recipe/native.bbclass`, `classes-recipe/nativesdk.bbclass`,
`classes/multilib.bbclass`, `classes-global/base.bbclass` `base_eventhandler`,
`lib/oe/classextend.py`, `lib/oe/utils.py` `set_class_filter`):

- **How BitBake makes a variant.** `multi_finalize` applies the bbappends, then
  `safe_d = d`, `d = createCopy(safe_d)` and `finalize(fn, d)`: the base recipe is finalised
  on a copy. `BBCLASSEXTEND` and `PN` are read from **that finalised copy**
  (`d.getVar("BBCLASSEXTEND")`, `pn = d.getVar("PN")`), so anonymous python and handlers can
  change them. Each word `ext` of `BBCLASSEXTEND.split()` is split with `ext.split(':', 2)`:
  with more than one part, class `eext[0]` and variant `eext[1]` (`multilib:lib32`);
  otherwise the word is the class. For each word `_create_variants` copies **`safe_d`**
  (before finalisation, so none of the base's finalisation is carried over) and runs
  `extendfunc`: for a word with an argument `setVar("BBEXTENDCURR", class)` and
  `setVar("BBEXTENDVARIANT", variant)`; for a plain word `setVar("PN", "<pn>-<word>")`; then
  the class is inherited. Each variant is then finalised (`finalize(fn, d, variant)`), a
  `SkipRecipe` setting `__SKIPPED`. Variants are made from the base only (the loop runs
  over `datastores` before any variant is added), so they do not chain. A plain `setVar`
  from code drops the variable's `:append` / `:prepend` / `:remove` lists and its active
  override variants (`data_smart.setVar` without `parsing`).
- **When the class is inherited** (by release; corrected in w11 from the branches'
  `lib/bb/parse/ast.py`). Before `139f61fe9` "ast: Change deferred inherits to happen per
  recipe" (2025-06-06): `multi_finalize` runs the recipe's deferred inherits (`while True:
  ... __BBDEFINHERITS ... BBHandler.inherit(..., deferred=True)`) **once, on the base
  recipe after its bbappends, before `safe_d = d`**, so before any variant is made and with
  the base's `PN` and overrides; `extendfunc` then inherits the class at once
  (`BBHandler.inherit(extendedmap[name], fn, 0, d)`). That is the code of tag `yocto-5.0`
  (BitBake 2.8.0) to `yocto-5.0.10` and of the heads of branches `2.10` (Styhead) and `2.12`
  (Walnascar), which never got the change. With `139f61fe9` (branch `2.8` from tag
  `yocto-5.0.11`; branches `2.16` and `2.18`, where it came with `8e741b2e8` "ast/BBHandler:
  Add support for BB_DEFER_BBCLASSES"), the deferred inherits run in `finalize`, per
  variant, and `extendfunc` appends the class to `__BBDEFINHERITS`, so the class comes
  after the recipe's deferred inherits and those are expanded in the variant. (`2.6` has no
  `inherit_defer`.) BitBake's `__version__` in `lib/bb/__init__.py` is `2.8.0` from
  `yocto-5.0` to `yocto-5.0.12` and `2.8.1` from `yocto-5.0.13` (`1c9ec1ffd` "bitbake: Bump
  version to 2.8.1", 2025-09-03, after `139f61fe9`), so on Scarthgap the version alone
  cannot tell 5.0.11 and 5.0.12 from 5.0.10. **sous-chef** (w11, `release::ClassExtendOrder`,
  `release::workspace_bitbake`, `release::class_extend_order`): Whinlatter on, per
  variant; Styhead and Walnascar, base-then-class (no note: it is known); Scarthgap: the
  workspace's BitBake checkout, found as OE-core's `scripts/oe-buildenv-internal` finds it
  (`$OEROOT/bitbake`, else `$OEROOT/../bitbake`, `OEROOT` the directory above the layer of
  collection `core`), decides by its `ast.py` line, else by a `__version__` from 2.8.1 on;
  when neither tells (no checkout, or 2.8.0 with an `ast.py` not recognised), the replay
  follows 5.0 to 5.0.10 and, only for a recipe that has deferred inherits, says that 5.0.11
  and later order them the other way and why it could not tell.
  `Feature::ClassExtendDeferred` is still Whinlatter on (used through
  `class_extend_order`).
- **`RecipePreDeferredInherits`** (BitBake `205d461c0` "event: Add event for deferred
  inherits", branches `2.16` on; OE-core `d58f94d568` "base: Add deferred class event
  handler", Whinlatter and Wrynose): `finalize` fires it with `inherits = [x[0] for x in
  __BBDEFINHERITS]` (the arguments as written) before the deferred inherits are parsed, and
  OE-core's `base_eventhandler` sets `CLASSOVERRIDE = "class-<c>"` for the first `c` of
  `native`, `nativesdk`, `crosssdk`, `cross` that is in that list (exact match). For a
  variant on a release with deferred class extension, this is what makes
  `PREFERRED_TOOLCHAIN:class-native` count when `inherit_defer toolchain/${TOOLCHAIN}` is
  expanded. `Feature::DeferredInheritsClassOverride` (Whinlatter on); the replay does it
  when `base_eventhandler`'s `eventmask` names `bb.event.RecipePreDeferredInherits`.
- **Names.** The variant's `PN`: `<pn>-native` (`extendfunc`), `nativesdk-<pn>`
  (`nativesdk_virtclass_handler` on `RecipePreFinalise`: when `PN` ends with `-nativesdk` or
  starts with `nativesdk-`, `MLPREFIX = "nativesdk-"` and `PN = "nativesdk-" +
  PN.replace("-nativesdk", "").replace("nativesdk-", "")`), `<variant>-<pn>`
  (`multilib_virtclass_handler`: `MLPREFIX = "<variant>-"`, `PN = "<variant>-" +
  getVar("PN", False)`). The variant's file name is `virtual:<word>:<file>`
  (`realfn2virtual`); `FILE` stays the base file.
- **`FILE_LAYERNAME`.** A build parses every collected file by its real name
  (`CookerParser`: `calc_bbfile_priority(filename)[2]`, then `_parse_recipe` sets
  `FILE_LAYERNAME` before the base is parsed), so every variant has the layer's
  collection name. `bitbake -e <variant>` passes the **virtual** file name to
  `calc_bbfile_priority`, which no `BBFILE_PATTERN` matches, so there `FILE_LAYERNAME` is
  `None` (unset; `OVERRIDES` keeps a literal `layer-${FILE_LAYERNAME}`). sous-chef gives the
  build's value (differential gap `variant-layername`).
- **What the classes do at parse time** (OE-core Wrynose):
  - `native.bbclass`: plain assignments (`CLASSOVERRIDE = "class-native"`,
    `MACHINEOVERRIDES = ""`, the `TARGET_*` / `HOST_*` / path variables, ...), replayed.
    `native_virtclass_handler` (`RecipePreFinalise`), when `PN` ends with `-native`:
    `oe.utils.set_class_filter` sets `DISTRO_FEATURES` to python; when `"native" in
    BBCLASSEXTEND` (a substring test, so `nativesdk` alone also passes) it `setVarFilter`s
    `DEPENDS`, `RDEPENDS`, `RRECOMMENDS`, `RSUGGESTS`, `RPROVIDES`, `RREPLACES`, `PACKAGES`,
    `PACKAGES_DYNAMIC`, `PROVIDES` (`native_filter`) and renames `<VAR>:${PN}-x` package
    variables. Flagged, never computed; except (w11) the `PROVIDES` filter, computed on a
    static value (see "Providers and versions"), and (acc-helpers) the read filters and
    `set_class_filter` below ("Class-extension read filters").
  - `nativesdk.bbclass`: plain assignments, replayed; `nativesdk_virtclass_handler` (the
    rename above, reproduced; `DISTRO_FEATURES` flagged); anonymous python (when `PN` starts
    with `nativesdk-`): `oe.classextend.ClassExtender` filters on `DEPENDS`,
    `PACKAGE_WRITE_DEPS`, `PROVIDES`, `rename_package_variables(PACKAGEVARS)` (filters
    `PACKAGES`, `PACKAGES_DYNAMIC`, renames `<VAR>:<pkg>`), `map_packagevars` (`RDEPENDS`,
    `RRECOMMENDS`, `RSUGGESTS`, `RPROVIDES`, `RREPLACES`, `RCONFLICTS`, `PKG`),
    `LIBCEXTENSION` / `ABIEXTENSION`. Anonymous python is not run (it is opaque: it hands
    `d` to `ClassExtender`), so those values may differ and the tools warn; except (w12)
    the `PROVIDES` filter, computed on a static value (see "Providers and versions"), and
    (acc-helpers) the `DEPENDS` / `PACKAGE_WRITE_DEPS` filters and the handler's
    `set_class_filter` ("Class-extension read filters").
  - `multilib.bbclass`: `multilib_virtclass_handler` (`RecipePreFinalise`, when
    `BBEXTENDCURR == "multilib"`): skips (`SkipRecipe`) a recipe that provides
    `virtual/kernel`, inherits `module-base` or `kernel-fit-image`, or whose `BPN` is in
    `NON_MULTILIB_RECIPES`; `OVERRIDES` (raw) gets `pn-${PN}` replaced by
    `pn-${PN}:pn-<raw PN>`; an `image` gets `MLPREFIX`, `PN`, `:virtclass-multilib-<v>` on
    `OVERRIDES` and `TARGET_VENDOR:virtclass-multilib-<v>`; a `cross-canadian` recipe the
    sysroot paths, `MLPREFIX` and the override (not `PN`); then skips for `native`,
    `nativesdk` / `crosssdk`, and `allarch` that is no `packagegroup` while
    `MULTILIB_VARIANTS` is empty; copies `SKIP_RECIPE[pn]` to `SKIP_RECIPE[<v>-pn]`; sets
    `MLPREFIX`, `PN`, the override, extends `INCOMPATIBLE_LICENSE_EXCEPTIONS` with the
    prefixed names and takes `DEFAULTTUNE:virtclass-multilib-<v>`; `STAGING_KERNEL_DIR`,
    `SSTATE_ARCHS_TUNEPKG`, `ALL_MULTILIB_PACKAGE_ARCHS`, `<MULTILIB_SAVE_VARNAME>_MULTILIB_ORIGINAL`
    are set from other values. `multilib_virtclass_handler_postkeyexp`
    (`RecipePostKeyExpansion`): `ClassExtender` filters and renames as for nativesdk, plus
    `INITSCRIPT_PACKAGES`, `USERADD_PACKAGES`, `SYSTEMD_PACKAGES`, `UPDATERCPN` and the
    `ALTERNATIVE_PRIORITY*` reset; flagged, except (w12) the `PROVIDES` filter (see
    "Providers and versions").

#### Class-extension read filters (acc-helpers)

BitBake 2.18 `data_smart.py`: `setVarFilter(var, expr)` stores `expr` under `var`;
`getVarFlag(var, "_content", expand=True)` applies the filter of `var.split(":")[0]` to the
expanded value after `:remove`, only when the value is not empty (`bb.filter.apply_filters`,
an `eval` of the expression with `val` bound, cached by `(val, expr)`). So the filter acts on
every read: `d.getVar`, `${VAR}` references (the expansion reads through `getVarFlag`),
`bitbake -e`, the cache. The filter of `DEPENDS` is set before `handleVirtRecipeProviders`
(`ast.finalize`: `RecipePreFinalise` handlers, `expandKeys`, anonymous python, then
`handleVirtRecipeProviders`), which does `setVar("DEPENDS", " ".join(getVar("DEPENDS")
.split()))` unconditionally, so the stored value is the filtered one and the next read
filters it **again**: `suffix_filter_deps` sorts again after its renames (`nativesdk-zlib`:
stored `chrpath-replacement-native virtual/nativesdk-compilerlibs gcc-crosssdk-x86_64-oesdk-linux
virtual/nativesdk-libc`, printed `chrpath-replacement-native gcc-crosssdk-x86_64-oesdk-linux
virtual/nativesdk-compilerlibs virtual/nativesdk-libc`, seen in the live dump), and
`native_filter` of `binutils-cross-arm` gives `binutils-native-arm`, then
`binutils-native-arm-native`.

The OE-core Wrynose functions (`lib/oe/classextend.py`): `native_filter(val, pn, bpn,
regex=False, selfref=True)` (each word of `bb.utils.explode_deps(val)`: with `regex` a
`^...$` word gets `-native$` with `pn` replaced by `bpn` unless it ends with `-native$`; the
word `pn` stays, or is dropped with `selfref=False`; `-cross-` becomes `-native-`; a word
not ending with `-native` becomes `word.replace(pn, bpn) + "-native"`); `suffix_filter(val,
extname, prefixes)` (`add_suffix` on each word); `suffix_filter_deps` (`add_suffix` on each
name of `bb.utils.explode_dep_versions2(val)`, which **sorts** by name (default `sort=True`
since BitBake 1.38, commit `39d6a30a2`), keeps version constraints, raises
`VersionStringException` for `(` without an operator; a later name mapping to the same word
replaces its constraints in place; joined by `join_deps(..., False)`).

sous-chef (`eval::variant::VarFilter`, `ReplayNotes::filters`, `DataStore::var_filter`,
applied by `overrides.rs` finalisation through `DataStore::apply_read_filter`): a filter is
applied to a value that is certain; one that would raise flags the value; an uncertain value
is shown unfiltered (it is flagged already). Installed only when the workspace's code is
OE-core Wrynose's text, compared whole (`classfn::same_text`, constants in
`src/eval/classfn.rs`); kirkstone and scarthgap handlers `setVar` the mapped values instead
and are flagged as before:

| Code (Wrynose `33a6bd6cc8`) | Reproduced | Still flagged |
|---|---|---|
| `native.bbclass` `native_virtclass_handler` (`RecipePreFinalise`, `PN` ending `-native`) | `set_class_filter` on `DISTRO_FEATURES` (below); with `"native" in BBCLASSEXTEND` and `BPN` known: `native_filter(val, pn, bpn, selfref=False)` on `DEPENDS`, `native_filter(val, pn, bpn)` on `PACKAGES`, `regex=True` on `PACKAGES_DYNAMIC`; `PROVIDES` as before (w11) | `RDEPENDS`, `RRECOMMENDS`, `RSUGGESTS`, `RPROVIDES`, `RREPLACES` (also renamed per package by `map_dependencies`, not reproduced) |
| `nativesdk.bbclass` `nativesdk_virtclass_handler` | `set_class_filter` on `DISTRO_FEATURES`; `MLPREFIX`, `PN` as before | - |
| `nativesdk.bbclass` anonymous python (`PN` starting `nativesdk-`) | `suffix_filter_deps(val, 'nativesdk', [])` on `DEPENDS`, `suffix_filter(val, 'nativesdk', [])` on `PACKAGE_WRITE_DEPS`, `PROVIDES` as before (w12) | `rename_package_variables` (`PACKAGES`, `PACKAGES_DYNAMIC`, per-package renames), `map_packagevars`, `LIBCEXTENSION`, `ABIEXTENSION` |

`oe.utils.set_class_filter(var, features_var, filter_var, d)` (Wrynose `lib/oe/utils.py`):
`defaults = d.getVar(var)`; each word holding `}` is cut out (`defaults.replace(word, "")`,
with a `bb.warn`); `d.setVar(var, '${@oe.utils.class_filter_features("<defaults>",
"<features_var>", "<filter_var>", d)}')`. Reproduced as that `setVar` (an
`OpKind::EventHandler` rewrite) when the value is certain and holds no `"`, `\` or line
break; `class_filter_features` is on the inline python allowlist ("Inline python evaluated
statically"). On the live workspace `DISTRO_FEATURES` of the native and nativesdk variants is
not certain at that point (their `OVERRIDES` hold `os.uname()` through `BUILD_OS` /
`TARGET_ARCH`), so it stays flagged there, unless `sous-chef.toml [build_host]` gives both
values.

sous-chef (w10, `eval::variant`, `replay::recipe_pass` with `Replay::extend_variant`,
`Replay::finalize`, `Replay::class_extend_handlers`): a target naming a variant (by name,
resolved by `Providers::best_version` / `Providers::variant`, or by the pointer
`virtual:<word>:<layer>:<path>`) replays the base recipe and its bbappends, forks the store,
finalises the base on the fork to read `BBCLASSEXTEND` (its static words must list the word;
otherwise `NotFound`, saying when python could still make the variant) and `PN`, goes back to
the unfinalised store, applies `extendfunc` (`PN` / `BBEXTENDCURR` / `BBEXTENDVARIANT` as
`OpKind::ClassExtend` operations), inherits or defers the class by release, and finalises.
The handlers above are emulated only when the class defines them (a function of that name
whose `eventmask` names the event): their plain code is reproduced (`OpKind::EventHandler`
operations: `PN`, `MLPREFIX`, `OVERRIDES`, `CLASSOVERRIDE`, ...), their filters and renames
flag the variables (`python_vars`, with a note per variable naming the handler), and the
multilib skips are skip notes. A name is matched with OE-core's naming; when the evaluated
`PN` differs (a workspace whose class does not rename), a note says BitBake may know the
variant only by the evaluated `PN`. Only the words `native`, `nativesdk` and
`multilib:<variant>` are resolved by name. Checked against `bitbake -e gmp-native` and
`bitbake -e nativesdk-zlib` (differential, w10): no unflagged difference.

### Multiconfig

Read for x5 in BitBake **2.18.0** (`yocto-kiss/bitbake`, branch `2.18`) and, read-only from
the same repository, the `2.0` (Kirkstone) and `2.8` (Scarthgap) branches; OE-core
`wrynose`, `scarthgap` and `kirkstone`; kas **5.5**. **Checked against a running BitBake
on Scarthgap** (real-checks, 2026-11-20; BitBake 2.8.1, parse only): the release workspace
with `BBMULTICONFIG = "musl"` and `<build>/conf/multiconfig/musl.conf` (`TCLIBC = "musl"`,
`TMPDIR = "${TOPDIR}/tmp-musl"`), `bitbake -e` of zlib, curl, busybox, quilt-native,
core-image-minimal and virtual/libc in both configurations, and `bitbake-getvar`
(`tests/fixtures/outputs/live/differential-scarthgap-mc/`,
`tests/fixtures/outputs/live/real-checks/multiconfig/`). Confirmed: `BB_CURRENT_MC` is
`default` in the default configuration and `musl` in the other; the default
configuration's include history has OE-core's empty `meta/conf/multiconfig/default.conf`
right after `local.conf` and before the machine conf (the Scarthgap `require`); the
multiconfig file is found in `<build>/conf/multiconfig/` through `BBPATH` (`TCLIBC`'s
history in the musl dump: `set <build>/conf/multiconfig/musl.conf:2`, after
`bitbake.conf:394`'s `??=`, as the static history has it); `TCLIBC`, `TMPDIR`, `WORKDIR`
(`tmp-musl/work/core2-64-poky-linux-musl/...`), `TARGET_SYS`, `PREFERRED_PROVIDER_virtual/libc`
(`musl`, from `tclibc-musl.inc`) and the provider `bitbake -e mc:musl:virtual/libc` chose
(`musl_git.bb`) per configuration; the flag `do_install[mcdepends] = "${MCDEP}"` (with
`MCDEP:pn-curl` set) is expanded per recipe (`bitbake-getvar -f mcdepends`: the entry for
curl, empty for zlib) and is set in both configurations' curl alike (BitBake adds the
dependency only in the one it names first). **New, seen**: `bitbake -e mc:<name>:<recipe>`
prints `FILE_LAYERNAME` as `None`, so `OVERRIDES` holds a literal `layer-${FILE_LAYERNAME}`:
`showEnvironment` (2.8 and 2.18 `cooker.py`) takes the recipe's file name from
`buildTaskData`, which in a multiconfig is the virtual name `mc:<name>:<file>`, and
`calc_bbfile_priority` matches no `BBFILE_PATTERN` against it (the same as for a
`virtual:native:` variant). A build parses the real file name (`CookerParser`), and
`bitbake-getvar -r mc:musl:curl FILE_LAYERNAME` (tinfoil) printed `core`. **Also seen**:
the include history `bitbake -e mc:<name>:<recipe>` prints is the default
configuration's (`showEnvironment` emits `self.data.inchistory`, not the multiconfig
datastore's): it lists `multiconfig/default.conf`, not `musl.conf`, so the place of the
multiconfig file cannot be read from it (the variable histories do show the file). Not
checked: the rest of "Not yet verified".

**Reading `BBMULTICONFIG`, and one parse per configuration** (`lib/bb/cookerdata.py`
`CookerDataBuilder.parseBaseConfiguration`, the same on 2.0, 2.8 and 2.18):

- The default configuration is parsed first (`parseConfigurationFiles(prefiles,
  postfiles)`), then `multiconfig = (self.data.getVar("BBMULTICONFIG") or "").split()` is
  read from **that** datastore. For each word: a name whose first character is a digit is
  `bb.fatal("Multiconfig name '%s' is invalid as multiconfigs cannot start with a digit")`;
  otherwise `parseConfigurationFiles(prefiles, postfiles, config)` parses the whole
  configuration again and `ConfigParsed` is fired on the new datastore. With any
  multiconfig, `MultiConfigParsed(mcdata)` is fired on the default one (OE-core's
  `base_eventhandler` then sets the default datastore's `SIGGEN_EXCLUDE_SAFE_RECIPE_DEPS`
  from every configuration's value: not reproduced).
- `parseConfigurationFiles(self, prefiles, postfiles, mc = "")` starts from
  `bb.data.createCopy(self.basedata)` (the environment datastore, **not** a copy of the
  finished default configuration) and does `data.setVar("BB_CURRENT_MC", mc)` before any
  file is read; then `bblayers.conf`, the layer confs, `conf/bitbake.conf` and `INHERIT`,
  exactly as for the default configuration. So a `?=` in the multiconfig file competes with
  the others in parse order, wherever the file is included.
- The default name: `mc = ""` on 2.18 (since BitBake `0fa0d8d76`, "cooker/cache: Drop mc
  'default' string value", 2025-01-24, first released in 2.12 / Walnascar); `mc =
  "default"` on 2.0 and 2.8.
- After parsing, every datastore gets `__bbclasstype = "recipe"` and `__depends` renamed to
  `__base_depends`; each recipe is parsed once per configuration, on a copy of that
  configuration's datastore (`parseRecipeVariants`: the default, then `mc:<name>:<variant>`
  for each multiconfig; `_parse_recipe` sets `__BBMULTICONFIG` to the name).

**Where the multiconfig file is read.** BitBake itself never names
`conf/multiconfig/<name>.conf`: OE-core's `conf/bitbake.conf` requires it, right after
`include conf/local.conf` (on Wrynose also after the `addfragments` line) and before
`include conf/machine/${MACHINE}.conf`, `conf/machine-sdk/...`, `conf/distro/${DISTRO}.conf`
and the weak defaults that follow. So the multiconfig's `MACHINE` decides which machine conf
is read, and its `?=` win over every later `?=` (the machine conf's, the distro conf's, the
rest of `bitbake.conf`) but not over those of `local.conf`.

- Wrynose (`meta/conf/bitbake.conf:824`, since OE-core `ff469ab2e8`, "bitbake.conf: Handle
  empty BB_CURRENT_MC"): `require ${@"conf/multiconfig/${BB_CURRENT_MC}.conf" if
  "${BB_CURRENT_MC}" != "" else ""}`, which requires nothing for the default configuration.
- Kirkstone (`bitbake.conf:817`) and Scarthgap (`:828`): `require
  conf/multiconfig/${BB_CURRENT_MC}.conf`; the default configuration's name `default`
  makes it `conf/multiconfig/default.conf`, which OE-core ships, empty, in
  `meta/conf/multiconfig/`.
- A `require` (`ConfHandler.include_single_file`) looks in the including file's directory,
  then along `BBPATH`, whose first entry is the build directory: so
  `<build>/conf/multiconfig/<name>.conf` (where the BitBake manual,
  `bitbake-user-manual-intro.rst` "Executing a Multiple Configuration Build", puts it) and a
  layer's `conf/multiconfig/<name>.conf` (OE-core's `meta-selftest` ships `muslmc.conf`)
  are both found. A missing file is `ParseError("Could not require file
  conf/multiconfig/<name>.conf")`: the configuration, and so the whole run, fails.

**Targets** (`lib/bb/cooker.py` `buildTaskData`, `checkPackages`; `lib/bb/runqueue.py`
`split_mc`, `split_tid_mcfn`):

- `mc:<name>:<target>` (`k.startswith("mc:") and k.count(':') >= 2`; the name is
  `k.split(":")[1]`, the rest is the target); `mc::<target>` is the default configuration;
  an unknown name is `bb.fatal("Multiconfig dependency %s depends on nonexistent
  multiconfig configuration named %s")`. `mc:*:<target>` expands to every multiconfig plus
  the default (2.0 and 2.18).
- The old spelling `multiconfig:` is still accepted on the command line on 2.0, 2.8 and
  2.18: `checkPackages` rewrites a target starting with it (`pkg.replace("multiconfig:",
  "mc:")`). Nothing else (`mcdepends`, file names) knows it.
- Virtual file names (`lib/bb/cache.py` `realfn2virtual`, `virtualfn2realfn`, the same on
  2.0): `mc:<name>:` goes outside `virtual:<class>:`, so a native variant in a multiconfig
  is `mc:<name>:virtual:native:<file>`.
- Providers are per configuration: `taskdata[mc].add_provider(localdata[mc],
  self.recipecaches[mc], k)`, with a recipe cache per multiconfig, so each configuration's
  own `PREFERRED_PROVIDER_*`, `PREFERRED_VERSION_*` and `BBMASK` decide.

**`mcdepends`** (`lib/bb/build.py` `add_tasks`; `lib/bb/taskdata.py` `add_mcdepends`;
`lib/bb/runqueue.py` `add_mc_dependencies`; the same form on 2.0, 2.8 and 2.18):

- A task flag, `do_x[mcdepends] = "mc:<from>:<to>:<recipe>:<task> ..."`, read expanded
  (`d.expand(flags[name])`) for each task in `__BBTASKS` and split on whitespace; an entry
  that does not split into exactly five `:` fields is `bb.msg.fatal("... does not contain
  exactly four ':' characters ... 'mc:fromMC:toMC:packagename:task'")`. The first field is
  not checked; `<from>` is empty for the default configuration (OE-core's
  `multiconfig-image-packager` writes `mc::${MCNAME}:...`).
- The dependency is added only to the task in the configuration named `<from>` (`if mc ==
  frommc`); `<recipe>` is resolved with the providers of `<to>` (that configuration's
  `build_targets[pn]`). A `<to>` that is not enabled is `bb.fatal("Multiconfig '%s' is
  referenced in multiconfig dependency '%s' but not enabled in BBMULTICONFIG?")` on 2.8 and
  2.18; 2.0 has no such check (a `KeyError`). A task `<to>` lacks is "Task mcdepends on
  non-existent task" (2.8, 2.18).

**kas** (kas 5.5 `config.py` `get_multiconfig`, `get_bitbake_targets`; `libcmds.py`
`WriteBBConfig._write_local_conf`; `schema-kas.json`, `target`): kas has no multiconfig
key. The generated `local.conf` is the `local_conf_header` entries, then `MACHINE ??=`,
`DISTRO ??=` and `BBMULTICONFIG ?= "<names>"`, the names being `target.split(':')[1]` of
every target (`KAS_TARGET`, else the files' `target`) that starts with `multiconfig:` or
`mc:`, collected in a Python `set` (their order is not defined) and joined with spaces;
without any it writes `BBMULTICONFIG ?= ""`. A `local_conf_header` line setting
`BBMULTICONFIG` comes first and so beats the `?=`. kas passes the targets to `bitbake` as
they are (`plugins/build.py`). The multiconfig files must come from a layer or the build
directory: kas writes none.

**sous-chef** (`src/eval/multiconfig.rs`, `eval::Target::mc`):

- An evaluation with `mc` replays the configuration from the start with `BB_CURRENT_MC` set
  before `bblayers.conf`, and follows `bitbake.conf`'s `require` where it is written: the
  Kirkstone / Scarthgap form expands by itself; OE-core's Wrynose python form is recognised
  as written (`multiconfig::oe_require_words`, whitespace ignored) and gives
  `conf/multiconfig/<name>.conf`. A `bitbake.conf` that never requires the file gets a note
  saying nothing of it was read. `machine` / `distro` arguments are pinned on top, as in the
  default configuration. The cache key includes the name, so each configuration is a
  configuration pass of its own. A target note names the configuration and the file.
- The default configuration sets `BB_CURRENT_MC` as BitBake does (acc-unfollowed; before,
  it was left unset and both forms of the `require` were unfollowed references): `""` from
  BitBake 2.12 on, `default` before (`Feature::DefaultMcNamedDefault`). So the Wrynose
  python `require` requires nothing (`include`/`require` split the expanded text on
  whitespace and include each word, `ConfHandler.include`: an empty text includes nothing,
  for `require` too), and the Kirkstone / Scarthgap one reads OE-core's empty
  `conf/multiconfig/default.conf`. Both are resolved exactly. `mcdepends` still decides
  `applies` against `""` for the default configuration: BitBake's task ids name it `""`
  (`runqueue.py` `add_mc_dependencies`, `if mc == frommc`) whatever its `BB_CURRENT_MC`.
- The workspace's configurations (`multiconfig::list`, shown by `status`): `BBMULTICONFIG`
  of the default configuration, split as BitBake does (uncertain when python, an
  unresolved name or an uncertain include may change it), each name with the first
  `conf/multiconfig/<name>.conf` along the `require`'s search path; a name without a file
  and a name starting with a digit are problems, not errors; `conf/multiconfig/*.conf` files
  no name uses are listed as present. In a kas project without a build directory the names
  are kas's (above). The index reads `<build>/conf/multiconfig/*.conf` as well (before x5
  only `<build>/conf/*.conf`).
- An unknown name is an error listing the known ones; a listed name without a file is an
  error too (BitBake cannot parse it). With an uncertain `BBMULTICONFIG`, a name whose file is
  present is accepted, with a note.
- Not reproduced: the `ConfigParsed` / `MultiConfigParsed` handlers of each configuration,
  `__BBMULTICONFIG`, `mc:*:` wildcards, and the collection per configuration: the index's
  `BBMASK` marks, so the candidate files of provider selection, the `not_collected` notes
  and lint, are the default configuration's (an evaluation in a multiconfig whose `BBMASK`
  differs gets the existing `BBMASK` difference note).

## Providers and versions

- A recipe provides its `PN` and everything in `PROVIDES`.
- `PREFERRED_PROVIDER_<name>` picks among providers of e.g. `virtual/kernel`.
- `PREFERRED_VERSION_<pn>` picks a version (may use `%`). Otherwise the highest version in the
  highest-priority layer wins; `DEFAULT_PREFERENCE = "-1"` lowers a recipe.
- `BBMASK` hides files; `SKIP_RECIPE` / `COMPATIBLE_MACHINE` / `COMPATIBLE_HOST` skip recipes.

Checked against BitBake master (2026-11), `lib/bb/providers.py`
(`versionVariableMatch`, `preferredVersionMatch`, `sortPriorities`,
`findPreferredProvider`, `findLatestProvider`, `findBestProvider`, `_filterProviders`,
`filterProviders`). This is what `src/eval/providers.rs` reproduces:

- **Version variables** are read from the configuration datastore, first set wins:
  `<K>_VERSION:pn-<pn>`, then `<K>_VERSION_<pn>`, then `<K>_VERSION` (`OVERRIDES` are not
  used for the `pn`, because a `pn` may contain `_`). `K` is `REQUIRED` (takes precedence;
  no match is an error, no provider) and `PREFERRED` (no match: a note, then the latest).
- **Matching** (`preferredVersionMatch`): the value is split with
  `(\d+:)*(.*)(_.*)*`: a leading `N:` is the epoch, compared with `PE`; the middle group is
  greedy, so a `_rN` suffix stays in the version and the revision never takes part. The
  version matches when equal to `PV`, or when it ends in `%` and `PV` starts with the rest.
- **Order of files of one `PN`** (`sortPriorities`): buckets by layer priority, highest
  first; inside a bucket by `DEFAULT_PREFERENCE` ascending, then the order the files were
  collected. `findPreferredProvider` takes the first match in that order, bucket by bucket,
  so with a pattern such as `1.%` a file with a *lower* `DEFAULT_PREFERENCE` in the same
  layer priority is found first.
- **Latest** (`findLatestProvider`) looks only at the highest priority bucket: a file
  replaces the current pick when its `DEFAULT_PREFERENCE` is higher, or equal with a higher
  `(PE, PV, PR)` (`bb.utils.vercmp`: epoch as an integer, then `PV`, then `PR`). So
  `DEFAULT_PREFERENCE` outranks the version but never a layer priority.
- **Providers of a name** (`_filterProviders`): every file that provides it (`PN` or a
  `PROVIDES` word), grouped by `PN` in sorted order; per `PN` the preferred-version file
  (if a `PREFERRED_VERSION` matches) goes to a first list, the latest file of the others to
  a second; the eligible list is the first list then the second; a `PN` equal to the name
  is moved to the front. `filterProviders` then reads `PREFERRED_PROVIDER_<name>` (e.g.
  `PREFERRED_PROVIDER_virtual/foo`) and, if an eligible file has that `PN`, moves it to the
  front and marks the choice unique. **`PREFERRED_PROVIDERS`** (read for w10: BitBake
  2.18.0 `lib/bb/cooker.py` `BBCooker.handlePrefProviders`, called once after parsing,
  and `lib/bb/providers.py` `filterProviders`; the same code on branch `2.0`, so on every
  supported release): for each multiconfig, a copy of the configuration datastore gets
  `bb.data.expandKeys`, then `(getVar('PREFERRED_PROVIDERS') or "").split()`; each word is
  `(providee, provider) = p.split(':')`, and a word that does not split into exactly two
  parts is logged as critical ("Malformed option in PREFERRED_PROVIDERS variable") and
  skipped; a providee already in `recipecaches.preferred` with a different provider logs an
  error ("conflicting preferences for X: both A and B specified") and the later word is
  stored anyway (the last one wins). `filterProviders` then does `prefervar =
  getVar('PREFERRED_PROVIDER_<item>')` and, when that is set and not empty, **replaces**
  the `PREFERRED_PROVIDERS` entry with it (even when it names no eligible provider); the
  entry left is used as above (move that `PN` to the front, unique). The runtime path
  (`filterProvidersRunTime`) does not read it. Without a unique
  choice and with several eligible files BitBake fires `MultipleProviders`
  (`taskdata.add_provider_internal`), adds every eligible file as a build target, and the
  runqueue uses `build_targets[name][0]`: **the first one** (settled in
  `taskdata.py` and `runqueue.py`, BitBake 2.18.0).

sous-chef differences: the candidates are the recipes whose `PN` or static `PROVIDES` (also
in an include, class or bbappend of the recipe) names the item in the index, confirmed by
evaluating each; a `PROVIDES` word that needs expansion, or one from a global class, is not
found. The file order inside a bucket is layer then path, not BitBake's collection order.
`DEFAULT_PREFERENCE`, `PE` and `PR` come from evaluating each candidate only when some
non-`.conf` file (or a `.conf` statement with an override) sets one of them; values set by
anonymous python are not seen. `BBMASK`, `SKIP_RECIPE` and `COMPATIBLE_*` are not applied.
(w10, w11) `BBCLASSEXTEND` variants. **What BitBake does** (2.18.0 `lib/bb/cache.py`
`CoreRecipeInfo.__init__` and `add_cacheData`, read for w11): every variant's finalised
datastore gets its own cache entry, `provides = explode_deps(getVar("PROVIDES"))` read
**after** finalisation (so through any filter its class set), `pn = getVar("PN")`;
`fn_provides[virtualfn] = [pn] + provides`, and `pkg_pn[pn]` gets the virtual file name. A
skipped variant is not added. So a variant is a provider of its `PN` and of its rewritten
`PROVIDES`, beside any real recipe of the same name, and `findBestProvider(<variant PN>)`
chooses among all files of that `PN` with the version variables of **the variant's**
`PN` (`PREFERRED_VERSION_<pn>-native`). **sous-chef** (w11): `Providers::best_version`
counts the `native` / `nativesdk` variants of the base recipes whose finalised
`BBCLASSEXTEND` lists the word as files of the variant's `PN` beside real recipes of that
name (multilib variants only when no recipe has the name); `Providers::providers` finds
variant candidates through `variant::provides_forms` (the base words the class can turn
into the name: `x` and `x-native` for `x-native`, `a-cross-b` for `a-native-b`,
`virtual/x` and the passed-through words for `virtual/nativesdk-x` / `nativesdk-x`),
evaluates each variant and confirms it as for a real recipe; multilib variants are found
by their `PN` only, and only when nothing else provides the name (w11; since w12 also
through `PROVIDES`, below). The variant's `PROVIDES`:
for `native`, `native_virtclass_handler` sets `native_filter` (OE-core Wrynose
`lib/oe/classextend.py`) on it, which BitBake applies to the expanded value on every read
(`data_smart.getVarFlag` -> `bb.filter.apply_filters`, only for a non-empty value); the
replay computes it when the value is static and no anonymous python sets `PROVIDES` by name
(and `BPN` is static when a word holds the variant's `PN`), recorded as a `handler` row with
a note, else flags it. For `nativesdk` the filter is set by the class's anonymous python
and for multilib by `multilib_virtclass_handler_postkeyexp`, both through
`ClassExtender(extname, prefixes, d).set_filter("PROVIDES", deps=False)`, which installs
`suffix_filter(val, extname, prefixes)`: `add_suffix` on each word of `val.split()`,
joined with one space (OE-core Wrynose `lib/oe/classextend.py`, read). `add_suffix(val,
extname, prefixes)`, in order: a word starting with `<extname>-` stays; one ending in
`-native` or `-native-runtime`, or holding `nativesdk-`, `-cross-` or `-crosssdk-` stays;
one starting with `<p>-` for a `p` in `prefixes` stays; `kernel-*` and `virtual/kernel`
stay; `rtld*` and `*-crosssdk` stay; a trailing `-<extname>` is removed (`str.replace`,
every occurrence); `virtual/x` becomes `virtual/<extname>-x` unless `x` starts with
`extname` or the word has three or more `-` and ends in `-go`; an absolute path or a
whole `${...}` stays; anything else not starting with `extname` gets `<extname>-` in
front. `nativesdk.bbclass` (read): `pn = d.getVar("PN")`, `if not
pn.startswith("nativesdk-"): return`, then `ClassExtender("nativesdk", [], d)`, so the
prefixes are empty. `multilib.bbclass` (read): for a non-`image` recipe with
`BBEXTENDCURR == "multilib"`, `prefixes = (d.getVar("MULTILIB_VARIANTS") or
"").split()` and `ClassExtender(variant, prefixes, d)`, `variant = BBEXTENDVARIANT`, also
for `cross-canadian` (its return comes after the `PROVIDES` filter). OE-core's
`conf/multilib.conf` sets `MULTILIB_VARIANTS = "${@extend_variants(d,'MULTILIBS','multilib')}"`
(python) and `BBCLASSEXTEND:append = " ${MULTILIBS}"`. **sous-chef (w12)** computes both
like the `native` one, when the value is static and no other python sets `PROVIDES` by
name: `nativesdk` when the anonymous function is the one read (the `ClassExtender` line
with `[]` and the `set_filter("PROVIDES", deps=False)` at the function's top level, and
`PROVIDES` named nowhere else in it) and `PN` starts with `nativesdk-` (a `PN` not known
statically flags it); multilib when the handler is the one read and the variant is known,
with the prefixes from a static `MULTILIB_VARIANTS`; when that holds python (as in
OE-core), a word is still computed when the prefixes cannot touch it (no `-` in it, or
decided before the prefix test), and otherwise `PROVIDES` is flagged with a note naming
the word and `MULTILIB_VARIANTS`. A variant whose `PROVIDES` stays flagged is listed as an
uncertain provider (`python`). `Providers::providers` also finds multilib variants through
their rewritten `PROVIDES` (`variant::multilib_provides_forms`: `<v>-x` from `x` and
`x-<v>`, `virtual/<v>-x` from `virtual/x`, and the words `add_suffix` passes through), for
the variants `v` the configuration's `BBCLASSEXTEND` lists as `multilib:<v>`; other
multilib variants by `PN` only, as before.
(w10) `PREFERRED_PROVIDERS` is read as above (`Providers::preference`,
`ProviderReason::PreferredProviders`): from the configuration's value, its static words
only (a value with python adds a note that an entry may be missing); a malformed word
naming the item and a conflicting pair for it are notes; `PREFERRED_PROVIDER_<name>` wins,
with a note when it replaces a different entry.

Confirmed on the live environment (used by `org/policy-in-recipe`; BitBake 2.18.0 `providers.filterProviders(...,
cfgData, ...)` and `cooker.handlePrefProviders`, and observed: `bitbake -e virtual/kernel`
gives `FILE=.../meta-kiss/recipes-kernel/linux/linux-kiss_7.0.bb` from
`PREFERRED_PROVIDER_virtual/kernel ?= "linux-kiss"` in the machine conf):
`PREFERRED_PROVIDER_*` is read only from the configuration datastore, so a recipe's own
value never takes part in the choice.

### `PACKAGECONFIG`

Checked against OE-Core `master` 2026-11 `meta/classes-global/base.bbclass` (anonymous
python) and the Yocto reference manual (`PACKAGECONFIG`, 6.1): `PACKAGECONFIG[f] =
"a,b,c,d,e,g"`, up to six comma-separated fields (more is a `bb.error`): 1 extra configure
arguments (`PACKAGECONFIG_CONFARGS`) when `f` is in `PACKAGECONFIG`, 2 the same when it is
not, 3 build dependencies (`DEPENDS`), 4 runtime dependencies (`RDEPENDS:${PN}`), 5 runtime
recommendations (`RRECOMMENDS:${PN}`), 6 conflicting options (an enabled conflict is fatal).
Flags are iterated in sorted order; a word of `PACKAGECONFIG` with no flag is ignored; no
flag name is special. The additions are made by anonymous python, which sous-chef does not
run: `deps` lists them from the flags and says so.

**BitBake's own flags on `PACKAGECONFIG`** (OE-core Wrynose
`meta/classes-global/base.bbclass` anonymous python lines 471-549, BitBake 2.18.0
`lib/bb/data_smart.py` `getVarFlags`, `lib/bb/data.py` `build_dependencies`,
`lib/bb/cooker.py` `getAllKeysWithFlags`): `pkgconfigflags = d.getVarFlags("PACKAGECONFIG")`
returns every flag except the internal ones (names starting with `_` or `:`), and the loop
skips none, so OE-core's own `PACKAGECONFIG[vardepvalue] = "${PACKAGECONFIG}"`
(`bitbake.conf:942`) and `PACKAGECONFIG[doc] = "..."` (`documentation.conf:311`) go through
it like options. Each adds nothing unless its name is a word of `PACKAGECONFIG` (then field 1,
3, 4, 5) or its text has a non-empty second comma field (then that field goes to
`PACKAGECONFIG_CONFARGS`). Those flag names are BitBake's: `doc` (documentation; the
`getAllKeysWithFlags(["doc", "func"])` dump), `vardeps`, `vardepvalue`, `vardepsexclude`,
`vardepvalueexclude`, `exports`, `prefuncs`, `postfuncs`, `lineno`, `filename`
(`build_dependencies`, the task signature), `export`, `unexport`, `func`, `python`. The `deps`
tool (`kind=packageconfig`) lists such a flag as an option only when it would add something
by the rule above, and names the others in a note; a `${@...}` word of `PACKAGECONFIG` is
one row, "unknown", never an option (see "Splitting list values").

## Files and patches

`file://` entries in `SRC_URI` are searched along `FILESPATH`, built from `FILESEXTRAPATHS`
and the directories `${BP}`, `${BPN}` and `files` next to the recipe, each also tried with
override subdirectories. A bbappend that adds files must do:

```
FILESEXTRAPATHS:prepend := "${THISDIR}/${PN}:"
```

(immediate expansion and the trailing colon both matter).

**Which `FILESEXTRAPATHS` forms keep the list** (checked against BitBake 2.18.0
`6e260eb6` `lib/bb/parse/ast.py` `DataNode.eval` and OE-core Wrynose `33a6bd6c`
`bitbake.conf:387` `FILESEXTRAPATHS ?= "__default:"`, `utils.bbclass` `base_set_filespath`,
`insane.bbclass` "FILESEXTRAPATHS-variable, must always use :prepend"):
`base_set_filespath` removes the text `__default:`, splits the rest on `:` and skips empty
entries; insane.bbclass warns when `__default` is no longer one of the `:`-split entries.
`predot` (`=.`) stores `value + old` and `postdot` (`.=`) `old + value`, unexpanded, at parse
time. So, in a recipe, `.inc`, bbappend or class (all parsed after `bitbake.conf`):

| Form | Result | Right? |
|---|---|---|
| `:prepend = / := "<p>:"` | `<p>:` before the final value | yes |
| `:append = / := ":<p>"` | `:<p>` after it | yes |
| `=. "<p>:"` | `<p>:__default:` | yes |
| `.= ":<p>"` | `__default::<p>` (the empty entry is skipped) | yes |
| `=. "<p>"` / `:prepend = "<p>"` | `<p>__default:`: the marker and the path are glued | no |
| `.= "<p>"` / `:append = "<p>"` | right after the default by luck, glued to any earlier append | no |
| `=`, `:=` | the default is gone | no |
| `+=`, `=+` | a space joins `<p>` to the neighbouring entry | no |
| `FILESEXTRAPATHS:<cond> =. "<p>:"` | builds `FILESEXTRAPATHS:<cond>` = `<p>:`, which replaces the list when `<cond>` is active | no |

In a `layer.conf` (parsed before `bitbake.conf`) `=.` / `.=` set the variable before the
`?=`, which then does nothing, so the default is lost; `:prepend` / `:append` are applied
at read time and are fine anywhere. `=.` / `.=` cannot be combined with `:=`, so the value
stays unexpanded: `${THISDIR}` (`base.bbclass`: `os.path.dirname(d.getVar('FILE'))`) and
`${FILE_DIRNAME}` expand late, to the directory of the `.bb`; that is right in the `.bb` and
in an `.inc` of the same directory, wrong in a bbappend or an `.inc` elsewhere.

Checked against OE-Core `9518ce9` and BitBake `5495a54`; this is what `recipe
show=sources` reproduces:

- **`FILESPATH`** is set in `meta/classes-global/base.bbclass`:
  `FILESPATH = "${@oe.utils.base_set_filespath(["${FILE_DIRNAME}/${BP}",
  "${FILE_DIRNAME}/${BPN}", "${FILE_DIRNAME}/files"], d)}"`, with `FILESEXTRAPATHS ?=
  "__default:"` and `FILESOVERRIDES = "${TRANSLATED_TARGET_ARCH}:${MACHINEOVERRIDES}:${DISTROOVERRIDES}"`
  in `bitbake.conf`. `base_set_filespath(path, d)` (`meta/lib/oe/utils.py`): removes
  `__default:` from `FILESEXTRAPATHS`; when the rest is not empty, its `:`-split entries go
  before `path`; the overrides are `(":" + FILESOVERRIDES).split(":")` **reversed** (so the
  last override first and the empty override last; an empty `FILESOVERRIDES` gives two empty
  overrides and every directory twice); the result is, **override by override, every path**
  `os.path.join(p, o)` (empty `p` skipped), joined with `:`. So an override directory of the
  recipe's `files/` is searched before a plain `FILESEXTRAPATHS` directory. `FILE_DIRNAME` is
  the recipe's directory (`FILE` is the `.bb` when the fetcher expands it). sous-chef takes
  the path list from the arguments as expanded in the store and the other values evaluated;
  it says the order is reconstructed.
- **Lookup** (`lib/bb/fetch/local.py` `localfile_searchpaths`): a `file://` path starting
  with `/` is used as it is; otherwise `bb.utils.which(FILESPATH, path)`: the first
  `<entry>/<path>` that exists (`os.path.exists`, so a directory matches). The path is the
  URL's location before the first `;` (`file://a/b.patch;striplevel=2` is `a/b.patch`).
- **Patches** (`meta/lib/oe/patch.py` `patch_path`, `src_patches`): any `SRC_URI` entry is
  a patch when its `apply` parameter is true (`oe.types.boolean`: `yes y true t 1`), or,
  without `apply`, when its extension after stripping `.gz` / `.bz2` / `.xz` / `.Z` is
  `.patch` or `.diff`; a local directory never is. (`mindate` / `maxrev` / `maxver`-style
  parameters can skip a patch at `do_patch` time: `should_apply`; sous-chef does not apply
  them.)
- **`Upstream-Status`** (`meta/lib/oe/qa.py` `check_upstream_status`, used by the
  `patch-status` QA check): a line matching
  `^Upstream-Status: (Pending|Submitted|Denied|Inappropriate|Backport|Inactive-Upstream)( .+)?$`
  (multiline, case-sensitive) is valid; else a line matching `upstream.*status`
  case-insensitively is "Malformed"; else "Missing".

### CVE metadata

What `recipe show=cve` reproduces (x4). Read in OE-core Wrynose `33a6bd6c`
(`meta/lib/oe/cve_check.py`, `meta/classes/vex.bbclass`, `meta/conf/cve-check-map.conf`,
`meta/lib/oe/patch.py`), and with `git show` on the `scarthgap` and `kirkstone` branch
tips (`meta/classes/cve-check.bbclass`, `meta/lib/oe/cve_check.py`), and the `nanbield` /
`mickledore` tips for when `CVE_STATUS` appeared. **Checked against a real report**
(y1-build, 2026-11-18; `tests/fixtures/outputs/live/y1-build/cve/`): `inherit vex` in a
`curl_%.bbappend` (the class is in `classes/`, so a recipe may inherit it; it touches
curl only, not the other recipes' signatures) and `bitbake -c generate_vex curl` (one
task, no dependencies, no network: `do_generate_vex` reads only the metadata and the
patches) wrote `tmp/deploy/cve/curl_cve.json` and the same file in `tmp/log/cve/` with
`cve-summary-index.txt` naming it. Its package has `name`, `layer` (`meta`), `version`,
`products` (`[{"product": "curl", "cvesInRecord": "No"}, {"product": "libcurl", ...}]`, the
product part of each `CVE_PRODUCT` word, de-duplicated), `cpes` (six
`cpe:2.3:*:<vendor>:<product>:8.19.0:*:*:*:*:*:*:*`) and 28 issues, each with `id`,
`status` and `link` (the NVD page of the id): 21 `Patched` with
`detail` `fix-file-included` and `patch-file` (a list of absolute paths, two for a CVE
fixed by two patches), 7 `Ignored` from `CVE_STATUS` (`detail` and `description`); no
data from the NVD (no scores, vectors or summaries; y3-leftovers: the y1 text said "no NVD
fields", but every issue has the `link`). The ids, statuses and details are what the rules below give for the recipe
(`recipe show=cve` matched all 28). The `BuildCompleted` handlers of the class
(`vex_save_summary_handler`, `vex_cleanup`) did not run when only a recipe inherits it: no
`cve-summary.json` was written and the index file was left behind. `sbom-cve-check` was not
tried: it needs `python3-sbom-cve-check-native` built and its database recipes'
`do_patch` (`SBOM_CVE_CHECK_UPDATE_DB_DEPENDENCIES`, fetched CVE lists), so other
recipes and the network.

- **Classes.** Kirkstone and Scarthgap have `cve-check.bbclass` (`do_cve_check`, needs the
  NVD database from `cve-update-nvd2-native`, network); Scarthgap and Wrynose have
  `vex.bbclass` (`do_generate_vex`, no NVD scan: only what the metadata declares). Wrynose
  **removed `cve-check.bbclass`** (OE-core `00de455f8d`, "classes/cve-check: remove
  class", in `yocto-6.0`); its scanning is `sbom-cve-check.bbclass` /
  `sbom-cve-check-recipe.bbclass` (an external tool on the SPDX 3 SBOM). `vex.bbclass`
  refuses to run with `cve-check` inherited (`SkipRecipe`). Both classes default
  `CVE_PRODUCT ??= "${BPN}"` and `CVE_VERSION ??= "${PV}"` and set `CVE_VERSION_SUFFIX ??=
  ""`; on Wrynose `spdx-common.bbclass` (inherited globally) sets the same two defaults.
- **`CVE_STATUS`** (Nanbield and later: `decode_cve_status` is on the `nanbield` branch,
  not on `mickledore`; Kirkstone has only `CVE_CHECK_IGNORE`, a list of ids
  `check_cves` skips). `extend_cve_status` (anonymous python of the class, once per
  recipe): every word of `CVE_CHECK_IGNORE` becomes `CVE_STATUS[id] = "ignored"` (with a
  deprecation warning), then for each word `G` of `CVE_STATUS_GROUPS`, every word of `${G}`
  gets `CVE_STATUS[id] = G[status]` (an unset `G` warns and is skipped); each step
  replaces what was there. `decode_cve_status`: Scarthgap `split(':', 1)`: detail before the
  first `:`, description after it, stripped; Wrynose `split(':', 4)`: `detail: cpe:vendor:
  product: description` gives vendor and product (with exactly four parts the code indexes
  a fifth and fails), `detail: cpe...` with fewer parts warns "Invalid CPE information" and
  keeps `*`; otherwise as Scarthgap. The detail is **not stripped** before
  `getVarFlag("CVE_CHECK_STATUSMAP", detail)`; an unknown detail warns and maps to
  `Unpatched`. `CVE_CHECK_STATUSMAP` is in `conf/cve-check-map.conf`, `require`d by
  `bitbake.conf`: Patched (`patched`, `backported-patch`, `cpe-stable-backport`,
  `fixed-version`, and on Wrynose `fix-file-included`, `version-not-in-range`), Unpatched
  (`unpatched`, `vulnerable-investigating`, Wrynose `version-in-range`), Ignored
  (`ignored`, `cpe-incorrect`, `disputed`, `not-applicable-config`,
  `not-applicable-platform`, `upstream-wontfix`), Wrynose `unknown` = Unknown. Wrynose's
  `get_patched_cves` keeps a `CVE_STATUS` entry only when `has_cve_product_match` (some
  `CVE_PRODUCT` word, `vendor:product` or `product`, matches, `*` matching anything), and
  an entry for a CVE a patch already fixes replaces it with a warning ("is overwriting
  previous status"); Scarthgap adds the `Patched` ones to the patched set and
  `check_cves` treats `Ignored` ones as ignored. All flags of `CVE_STATUS` are decoded,
  whatever their name.
- **Patches that fix CVEs** (`get_patched_cves` over `oe.patch.src_patches`: the patches of
  `SRC_URI` as above, matched on their **local path**): the file name gives the last
  `CVE-YYYY-N` in the path, case-insensitive, upper-cased (Wrynose
  `parse_cve_from_filename`, `\d{4,}` after the year; Scarthgap and Kirkstone `\d+`); the
  contents (only when the path is a file, so not a remote or compressed patch; UTF-8, else
  ISO-8859-1): Wrynose `parse_cves_from_patch_contents`: every `CVE-\d{4}-\d{4,}` on each
  line that **starts with** `CVE:` (any separator); Scarthgap and Kirkstone:
  `CVE:( CVE-\d{4}-\d+)+` matched **anywhere** in the text, the ids separated by single
  spaces after `CVE: `. Since x7 sous-chef takes which of these apply from the release
  table (`Feature::CveStatus`, Nanbield on; `Feature::CveStatusCpe`, Styhead on, OE-core
  `abca80a716`, on `styhead`, not on `scarthgap`; `Feature::CvePatchContentLines`,
  Walnascar on, OE-core `87c6da6816` "cve-check: Rework patch parsing", on `walnascar`, not
  on `styhead`: the change between Scarthgap and Wrynose is in Walnascar), and reads the
  workspace's `lib/oe/cve_check.py` (`def decode_cve_status`, `== "cpe"`, `def
  parse_cves_from_patch_contents`) only as a cross-check that adds a note when it disagrees
  (before x7 that file decided, as no `release::Feature` covered it).
- **Reports.** Per recipe `CVE_CHECK_RECIPE_FILE_JSON ?= "${CVE_CHECK_DIR}/${PN}_cve.json"`,
  `CVE_CHECK_DIR ??= "${DEPLOY_DIR}/cve"` (same in `cve-check` on Kirkstone and Scarthgap
  and in `vex`); a copy in `${CVE_CHECK_SUMMARY_DIR}` (`${LOG_DIR}/cve`) indexed by
  `cve-summary-index.txt` and merged at `BuildCompleted` into `cve-summary.json` (a
  symlink to `cve-summary-<timestamp>.json`). Schema (`cve_write_data_json`): `{"version":
  "1", "package": [{"name", "layer", "version", "products": [{"product", "cvesInRecord"}],
  "issue": [...]}]}`; `cve-check` issues have `id`, `summary`, `scorev2`, `scorev3`,
  `scorev4` (also on the `kirkstone` branch tip), `vector`, `vectorString`, `status`
  (`Patched` / `Unpatched` / `Ignored`), `link`, and `detail` / `description` from
  `CVE_STATUS`; `vex` issues have `id`, `status` (the mapping), `link`, `detail`,
  `description`, `patch-file` and the NVD fields only when present, plus `cpes` on the
  package. `sbom-cve-check` writes `${IMAGE_NAME}` / `${SPDX_RECIPE_SBOM_NAME}` (`${PN}-recipe-sbom`)
  `.sbom-cve-check.yocto.json` into `DEPLOY_DIR_IMAGE`, "in the same format as the
  cve-check class" by its doc flag; that tool's output was not read.

## Tasks

Checked against BitBake `5495a54` (`lib/bb/parse/ast.py` `AddTaskNode`, `DelTaskNode`,
`finalize`; `lib/bb/build.py` `addtask`, `deltask`, `add_tasks`); `recipe show=tasks`
reproduces it from the indexed statements:

- `addtask a b after x before y`: for each name, `ensure_task_prefix` (`do_` added), the
  `task` flag set, appended to `__BBTASKS` if not there; each `after` name (prefixed) is
  appended to the task's `deps` flag if missing; for each `before` name, the task is
  **prepended** to that task's `deps` if missing (even when that task does not exist yet).
  The names are not expanded (`add_tasks` expands them later); a repeated `addtask` only adds
  dependencies.
- `deltask a`: the argument is expanded and split; each task is removed from `__BBTASKS`
  (with its `task` flag), its `deps` flag deleted, and it is removed from every remaining
  task's `deps`.
- The statements run where they are in parse order (a class's `addtask` at its `inherit`),
  so the configuration classes (`base`) come first. Anonymous python runs before
  `add_tasks` and can call `bb.build.addtask` / `deltask`; `do_x[deps]` can also be set as a
  flag directly; neither is seen statically.

### What a task runs

Checked against BitBake 2.18 on yocto-kiss (`bitbake/lib/bb/build.py` `_exec_task`,
`exec_func`, `exec_func_shell`, `_task_data`; `lib/bb/runqueue.py`), and against real task
logs (var-taskfuncs, 2026-11):

- `_exec_task(fn, task, d)` refuses a name without the `task` flag (`No such task`). It
  copies the data (`_task_data`: `OVERRIDES` gets `task-<name>` in front, `_` in the name
  becoming `-`, then `expandKeys`), reads `getVarFlag(task, 'prefuncs', expand=True)` and
  `postfuncs` the same way, and runs `exec_func` on each prefunc (the expanded value split
  on whitespace), then on the task, then on each postfunc. A failure stops the rest.
- `[prefuncs]` / `[postfuncs]` are read only there: `exec_func(f)` called for a helper
  (another task's prefunc, `bb.build.exec_func` from python) does not run `f`'s own lists.
- `exec_func(func)`: every `[cleandirs]` entry (expanded) is removed and recreated first;
  every `[dirs]` entry is created and the function runs in the last one; `[lockfiles]` are
  held while it runs. A function with no value logs the warning `Function <f> doesn't
  exist` and returns (the task goes on); an empty one returns silently. These flags are
  read for each function separately, so a prefunc's own `[dirs]` apply to it.
- `[noexec]` tasks: the runqueue does not call `_exec_task` at all, it fires the started
  event and writes the stamp (`runqueue.py`, `noexec=True`): no prefuncs or postfuncs.
- `[fakeroot]`: `exec_func_shell` reads it on the function being run, not on the task.
- The lists are flags of the task, so the classes write them as `do_x[postfuncs] +=`
  (`remove-libtool.bbclass`: `remove_libtool_la`; `systemd.bbclass`: `${RMINITDIR}`, which
  is `rm_sysvinit_initddir` or `rm_systemd_unitdir` by `DISTRO_FEATURES`). Code that runs
  at the end of parsing also writes them through computed task names: `sstate.bbclass`'s
  anonymous python prepends `sstate_task_prefunc` and reorders `postfuncs` for each task in
  `SSTATETASKS`; `staging.bbclass`'s `staging_taskhandler` (`RecipeTaskPreProcess`)
  prepends `extend_recipe_sysroot` to `do_configure` and to every task whose `[depends]`
  names `populate_sysroot` (on a target recipe `base.bbclass`'s anonymous python adds
  `virtual/fakeroot-native:do_populate_sysroot` to `do_install[depends]`, so
  `do_install` gets it); `patch.bbclass` adds `patch_task_postfunc` when
  `PATCHTOOL = "git"` and `PATCH_COMMIT_FUNCTIONS = "1"`. None of these is run statically.
- Observed: zlib's `log.do_install.1630924` (target, yocto-kiss) runs
  `extend_recipe_sysroot`, then `do_install`, then `remove_libtool_la`, in that order, and
  `temp/` holds a `run.<function>.<pid>` script for each.

`var` on a task function (and `recipe show=tasks`, `funcs` column) lists the lists as the
metadata sets them, and names the anonymous python and event handlers whose bodies may
change them (`mcp/tools/taskfuncs.rs`); a write is dropped only when an enclosing `if` is
proved false or its loop runs over a certain variable that does not hold the task.

### Runtime dependencies and recommendations

What makes BitBake build a recipe for another one, read (y3-leftovers, 2026-11-19) in
BitBake 2.18.0 `6e260eb6` (`lib/bb/cache.py`, `lib/bb/taskdata.py`, `lib/bb/runqueue.py`)
and OE-core Wrynose `33a6bd6c` (`classes-global/base.bbclass`, `package.bbclass`,
`package_ipk.bbclass` and the other `package_*`, `insane.bbclass`, `classes/create-spdx-3.0.bbclass`,
`classes-recipe/native.bbclass`), checked against `bitbake -g curl` on the live build
(`task-depends.dot`, 78 recipes in `pn-buildlist`; live-verification.md, "y3-leftovers").

- **Which runtime relations count.** `bb.cache.CoreRecipeInfo` reads `RDEPENDS` and
  `RRECOMMENDS` only: `depvar` of the plain variable and `pkgvar` per package of
  `PACKAGES`; `add_cacheData` gives each package `rundeps[fn][pkg] = RDEPENDS +
  RDEPENDS:<pkg>` and `runrecs[fn][pkg] = RRECOMMENDS + RRECOMMENDS:<pkg>` (so the plain
  variable applies to every package). `TaskData.add_tasks` puts the words of both into the
  recipe's run targets (`rdepids`; "Added runtime recommendations" is only its debug
  message). From there they are the same: `add_unresolved` finds an `RPROVIDES` provider
  for each run target, and one with none (`NoRProvider`, `MultipleRProvider`) goes to
  `remove_runtarget`, which fails every recipe naming it, so a recommendation nothing
  provides fails the build as a missing `RDEPENDS` does. `RSUGGESTS`, `RCONFLICTS`,
  `RREPLACES` and `RPROVIDES` (other than as providers) are not read by the cache's
  dependency fields: they cause no task. `BAD_RECOMMENDATIONS` and
  `PACKAGE_INSTALL_ATTEMPTONLY` act at rootfs time (image classes), not in the build.
- **Which tasks they pull.** A run target matters through the `rdeptask` and `recrdeptask`
  flags (`runqueue.py`: `rdeptask` adds the named task of the provider of each run target,
  `recrdeptask` does so recursively over build and run targets). OE-core sets
  `do_build[rdeptask] += "do_package_write_<type>"` and `do_package_write_<type>[rdeptask]
  = "do_packagedata"` (the `package_*` classes), `do_build[rdeptask] += "do_package_qa"` and
  `do_package_qa[rdeptask] = "do_packagedata"` (`insane.bbclass`), and with SPDX 3
  `do_create_package_spdx[rdeptask] = "do_create_spdx"`. Seen in `task-depends.dot`:
  `curl.do_build -> ca-certificates.do_package_write_ipk` and `-> ...do_package_qa`,
  `curl.do_package_write_ipk -> ca-certificates.do_packagedata`; ca-certificates is named by
  no other relation of curl than `RRECOMMENDS:libcurl` (`curl_8.19.0.bb:200`).
- **`PACKAGECONFIG`.** `base.bbclass` appends field 4 to `RDEPENDS:${PN}` and field 5 to
  `RRECOMMENDS:${PN}` (`appendVar`, with the `-native` / `nativesdk-` / multilib renaming
  of `expandFilter` for both `DEPENDS` and `RRECOMMENDS`).
- **Build dependencies besides `DEPENDS`.** The `depends` flag of a task
  (`<recipe>:<task>` words; `runqueue.py` makes the task wait for that task of the
  provider). Static in OE-core for `do_patch` (`PATCHDEPENDENCY`, `patch.bbclass`),
  `do_populate_sysroot` and `do_package_qa` (`POPULATESYSROOTDEPS`, `staging.bbclass`,
  `insane.bbclass`: `virtual/cross-binutils`, rewritten to its provider by
  `handleVirtRecipeProviders`); with python for `do_package_write_ipk`
  (`oe.utils.build_depends_string(PACKAGE_WRITE_DEPS, ...)`) and `do_create_spdx`; added
  by anonymous python for the fakeroot tasks (`virtual/fakeroot-native`, base.bbclass
  lines 571-579), `do_unpack` (the decompressors of `SRC_URI`: `xz-native`, `zstd-native`,
  ...; base.bbclass 658-690), `do_package` (`PACKAGE_DEPENDS`: `rpm-native
  dwarfsrcfiles-native file-native`, package.bbclass 232-243). `update-alternatives.bbclass`
  adds `virtual/update-alternatives` to `DEPENDS` by anonymous python (`ua_extend_depends`;
  opkg-utils on this build).
- **Native variants.** `native_virtclass_handler` installs `native_filter(val, pn, bpn,
  selfref=False)` on `DEPENDS` (and the filter with `selfref=True` on the runtime
  variables) when `PN` ends with `-native` and `"native"` is a substring of
  `BBCLASSEXTEND`; every read of `DEPENDS`, the cache's included, gets the filtered words,
  so `python3-native`'s `expat` is `expat-native` (seen: `python3-native.do_prepare_recipe_sysroot
  -> expat-native.do_populate_sysroot`). Since acc-helpers the evaluator computes this
  filter when the handler is OE-core's text ("Class-extension read filters"); `deps` lists the
  evaluated `DEPENDS` and maps word by word, through the same filter, the words of an
  uncertain `DEPENDS` and of the `PACKAGECONFIG` build fields.

## Build output

- Task logs: `${T}/log.do_<task>.<pid>` with a symlink `log.do_<task>` to the latest run;
  the generated script is `${T}/run.do_<task>.<pid>` with a symlink `run.do_<task>`
  (`BB_LOGFMT` / `BB_RUNFMT` defaults in bitbake `lib/bb/build.py`). `${T}/log.task_order`
  lists the runs. `T = "${WORKDIR}/temp"` and
  `WORKDIR = "${BASE_WORKDIR}/${MULTIMACH_TARGET_SYS}/${PN}/${PV}"` with
  `BASE_WORKDIR ?= "${TMPDIR}/work"` and `TMPDIR ?= "${TOPDIR}/tmp"` in OE-core
  `meta/conf/bitbake.conf` on scarthgap and master; kirkstone has
  `.../${PN}/${EXTENDPE}${PV}-${PR}`. Older releases also had `TMPDIR` names like
  `tmp-glibc` (`TCLIBCAPPEND`, now removed). All of these can be overridden, so ask
  `bitbake-getvar -r <pn> --value T` when the environment is available. (Checked:
  openembedded-core 9518ce9 of 2026-11-16, and the `kirkstone` and `scarthgap` branches'
  `bitbake.conf`.) **Confirmed live** (BitBake 2.18.0, OE-core `33a6bd6c`, kas
  build of yocto-kiss): `bitbake-getvar --value TMPDIR` is `<build>/tmp` (the yocto-kiss
  README's `tmp-glibc` is out of date); `bitbake-getvar -r curl --value T` prints only
  `<build>/tmp/work/armv7at2hf-neon-oe-linux-gnueabi/curl/8.19.0/temp`. After `-c fetch`,
  `T` holds `log.do_<task>.<pid>` and `run.do_<task>.<pid>` each with its symlink,
  `run.<function>.<pid>` without a symlink for every helper function run
  (`base_do_fetch`, `extend_recipe_sysroot`, `sstate_*`, ...), `depsig.do_<task>.<pid>`
  with a symlink, and `log.task_order` with one line per task:
  `<YYYYMMDD-HHMMSS.ffffff> do_<task> (<pid>): log.do_<task>.<pid>`. **After full builds**
  (y1-build, `tests/fixtures/outputs/live/y1-build/log/log.task_order`, checked by
  `tests/live_build.rs`): the same layout for every task (`log.do_<task>` and
  `run.do_<task>` symlinks for each task that ran, 21 at the end, `do_cleansstate`,
  `do_cleanall` and `do_generate_vex` among them; `depsig.do_<task>` for the 11 sstate
  tasks; and `run.<helper>.<pid>` for each helper per run: `sstate_*`,
  `extend_recipe_sysroot`, `autotools_preconfigure`, `package_do_shlibs`, ...);
  `log.task_order` gains a line per run, appended across builds (the fetch of the day before
  stayed first) until `WORKDIR` is removed: after `bitbake -c cleanall curl` `T` holds
  `log.do_cleansstate` and `log.do_cleanall` of that run, which are the first two lines of
  a new `log.task_order` (seen again in y3-leftovers). A task restored from the shared-state
  cache has its own `log.do_<task>_setscene` and `run.do_<task>_setscene` with symlinks
  (y3-leftovers, after a rebuild from sstate: 27 `log.do_*` symlinks, 7 of them
  `_setscene`).
  `WORKDIR` itself held `build/`, `sources/`, `image/`, `package/`, `packages-split/`,
  `pkgdata/`, `pkgdata-pdata-input/`, `pkgdata-sysroot/`, `sysroot-destdir/`,
  `recipe-sysroot/`, `recipe-sysroot-native/`, `deploy-ipks/`, `deploy-source-date-epoch/`,
  `license-destdir/`, `spdx/`, `pseudo/`, `source-date-epoch/`, `temp/`, and the files
  `configure.sstate` and `debugsources.list` (after a setscene restore also
  `sstate-install-<task>/` directories). In the sstate cache an archive is
  `<h0h1>/<h2h3>/sstate:<PN>:<MULTIMACH_TARGET_SYS>:<PV>:<PR>:<SSTATE_PKGARCH>:14:<hash>_<task>.tar.zst`
  (`14`: `SSTATE_VERSION`; the second field is `SSTATE_PKGSPEC`'s
  `${PACKAGE_ARCH}${TARGET_VENDOR}-${TARGET_OS}`, which is `MULTIMACH_TARGET_SYS` here) with
  `.siginfo` beside it, for the 11 tasks with `depsig.do_<task>` files. Every other task run
  also leaves a `<...>_<task>.tar.zst.siginfo` there without an archive (y3-leftovers: for
  curl `_fetch`, `_unpack`, `_patch`, `_prepare_recipe_sysroot`, `_configure`, `_compile`,
  `_install`, `_generate_vex`, `_clean`, `_cleansstate`, `_cleanall`).
- Cooker logs: `BB_CONSOLELOG ?= "${LOG_DIR}/cooker/${MACHINE}/${DATETIME}.log"`, i.e.
  `tmp/log/cooker/<machine>/<datetime>.log` (OE-core `bitbake.conf`).
- Failure text, as printed by bitbake 5495a54 (2026-11-16) and OE-core 9518ce9:
  - Task log lines are `LEVEL: message` (`DEBUG`, `NOTE`, `WARNING`, `ERROR`; critical
    also prints as `ERROR`). On the console, knotty prefixes messages from a task with
    `<PF> <task>: ` (`ERROR: hello-1.0-r0 do_compile: ...`).
  - knotty prints `ERROR: Logfile of failure stored in: <path>`, then the log under
    `Log data follows:` with `| ` (or ` | ` when `BBINCLUDELOGS_LINES` is set) prefixes,
    but only when `BBINCLUDELOGS` is set and the task's `errprinted` is false. BitBake
    2.18.0 `build.py` `ErrorCheckHandler.emit` sets that flag for every `ERROR` record and
    **clears** it for one logged with `forcelog` (`triggered = False`), and `TaskFailed`
    takes the flag as it is at the end: so the log is printed when the last `ERROR` of the
    task was a `forcelog` one, even after other `ERROR`s (y3-leftovers: the y1 text said
    a `forcelog` `ERROR` "does not count", which misses that it resets the flag). That is
    what the shell's `bbfatal_log` sends (`bb.error(value, forcelog=True)`), so OE's
    `configure failed` (from `bbfatal_log`) still gets the log printed (**seen live**,
    y1-build: `ERROR: curl-8.19.0-r0 do_configure: configure failed`, the `Execution of`
    line, `Logfile of failure stored in:`, then `Log data follows:` and 355 `| ` lines). Then
    `ERROR: Task (<recipe file>:<task>) failed with exit code '<n>'` (runqueue), and at
    the end `Summary: N task(s) failed:` with `  <file>:<task>` and `    log: <path>`.
  - A failing shell task: `ERROR: Execution of '<run file>' failed with exit code <n>`
    goes to the console only (the task log handler is removed first). Inside the log, the
    exit trap in the run script prints, under bash,
    `WARNING: <run file>:<line> exit <n> from '<command>'` and
    `WARNING: Backtrace (BB generated script): ` with `\t#<i>: <function>, <file>, line
    <n>` frames, innermost first, ending in `main`; under a non-bash `/bin/sh` only
    `WARNING: exit code <n> from a shell command.`. The run file has a
    `# line: <n>, file: <metadata file>` comment above each function; build.py maps a
    run-file line `L` in a function whose comment is at 0-based index `i` to metadata line
    `n + L - i - 2`. build.py can also add `Backtrace (metadata-relative locations):`, but
    only from the exception's captured stdout, which is `None` when the output is logged,
    so it is not expected in task logs (not seen in a real log). **Confirmed live**
    (y1-build, BitBake 2.18.0, bash; `tests/fixtures/outputs/live/y1-build/log/`): a failed
    `do_configure` logged `WARNING: <T>/run.do_configure.<pid>:279 exit 1 from 'exit 1'`
    and frames `#1: bbfatal_log, <run file>, line 279` ... `#5: main, <run file>, line 283`,
    one per line after a tab; `Execution of '<run file>' failed with exit code 1` was on
    the console (with the `<PF> <task>: ` prefix), not in the log; and the mapping holds: the
    `oe_runconf` frame (run-file line 255, its `# line: 87, file: .../autotools.bbclass`
    comment at 0-based index 244) is `autotools.bbclass:96`, the `bbfatal_log "configure
    failed"` line. An `EXPORT_FUNCTIONS` stub is emitted as `# line: 1, file: autogenerated`
    then `do_compile() {`, and a `do_compile:prepend` from a bbappend is written **inside
    that stub**, before `autotools_do_compile`, under the same comment: a failure in the
    prepend maps to `autogenerated:<n>`, not to the bbappend.
  - OE's `bbfatal_log` / `die` print `ERROR: <message>` (e.g. `oe_runmake failed`,
    `configure failed`).
  - A failing python task: `ERROR: Error executing a python function in exec_func_python()
    autogenerated:`, then `The stack trace of python calls that resulted in this
    exception/failure was:`, frames `File: '<file>', lineno: <n>, function: <f>` each
    followed by source lines (` *** NNNN:` marks the line), then
    `Exception: <Type>: <message>` (`bb.utils._print_exception`).
  - Fetch: `bb.fatal("Bitbake Fetcher Error: " + repr(e))` in `base_do_fetch`, e.g.
    `ERROR: Bitbake Fetcher Error: FetchError('Unable to fetch URL from any source.', '<url>')`;
    `FetchError` text is `Fetcher failure for URL: '<url>'. <msg>` or
    `Fetcher failure: <msg>`. Seen in a real log (BitBake 2.18.0, wget, an
    unresolvable `https://` URL; `tests/fixtures/outputs/live/broken-fetch/`): that line is
    preceded by `ERROR: Fetcher failure: Fetch command <export ...; /usr/bin/env wget
    --tries=2 --timeout=100 --output-document=... --continue --directory-prefix=... '<url>'
    --progress=dot --verbose> failed with exit code 4, see logfile for output` (the
    upstream attempt; exit 4 is wget's network failure); wget's own lines (`Resolving
    <host> ... failed: Name or service not known.`, `ERROR 404: Not Found.`) appear
    unprefixed after each `DEBUG: Running export ...` line; OE-core's `MIRRORS` are tried
    after upstream (`downloads.yoctoproject.org/mirror/sources/`,
    `mirrors.edge.kernel.org/yocto-sources/`), each with `DEBUG: Mirror fetch failure for
    url <mirror url> (original url: <url>)`. On the console the two ERROR lines carry the
    `<PF> do_fetch: ` prefix, then `Logfile of failure stored in:`, the runqueue line and
    the summary, as described above; no `Log data follows:`. What the `log` digest takes
    from this: the `Fetch command ... failed with exit code <n>, <output>` text is
    `runfetchcmd`'s (`lib/bb/fetch2/__init__.py`, BitBake 2.18 `6e260eb6`: `<output>` is
    `output:\n<stdout>\n<stderr>`, or `see logfile for output` when the command's output
    went to the log); the cause a user needs is the downloader's own first error line
    (`wget: unable to resolve host address '<host>'`, `<date> <time> ERROR 404: Not
    Found.`), not the command. The task's **exit status is not in the task log**: only
    `ERROR: Task (<file>:<task>) failed with exit code '<n>'` on the console
    (`runqueue.py` `TaskFailure`) carries it, so it is read from the build's console log
    (`BB_CONSOLELOG`) or a job's output. `do_fetch` itself is `base_do_fetch` of the global
    `base.bbclass` (`EXPORT_FUNCTIONS do_fetch`), which no recipe's inherit tree contains:
    the task-definition pointer looks in `base` and the static `INHERIT` classes too.
  - Patch: `NOTE: Applying patch '<name>' (<path>)`, then on failure
    `ERROR: Applying patch '<file>' on target directory '<dir>'` followed by the repr of
    the patch tool's `CmdError` (quilt's output with `\n` turned into newlines).
  - QA: `ERROR: QA Issue: <message> [<class>]` (or `WARNING:`), then
    `ERROR: Fatal QA errors were found, failing task.` (`meta/lib/oe/qa.py`).
  - The compiler, configure, make, wget and quilt messages inside logs are those tools'
    own formats; they were not checked against a source. Seen live: autoconf's
    `configure: error: <message>` (curl, y1-build), followed by OE's `NOTE: The following
    config.log files may provide further information.`, `NOTE: <B>/config.log` and
    `ERROR: configure failed`; wget's (see Fetch).

### Task signatures

What the `sigs` tool relies on (x4). Read in BitBake 2.18 `6e260eb6` (`lib/bb/siggen.py`
`SignatureGeneratorBasic.dump_sigtask`, `compare_sigfiles`, `dump_sigfile`, `build_pnid`;
`bin/bitbake-diffsigs`), with `git show` on the `2.0` (Kirkstone) and `2.8` (Scarthgap)
branches, and OE-core Wrynose `meta/lib/oe/sstatesig.py` `find_siginfo`.

- **On-disk format.** `dump_sigtask` writes `json.dump(data, sort_keys=True,
  separators=(",", ":"), cls=SetEncoder)` through `bb.compress.zstd.open(..., "wt")` on all
  three branches (sets as `{"_set_object": [...]}`): zstd-compressed JSON, not pickle (the
  `pickle` import in `bitbake-diffsigs` is only for the `UnpicklingError` handler).
  **Confirmed on a real file**: the live build's
  `tmp/stamps/armv7at2hf-neon-oe-linux-gnueabi/curl/8.19.0.do_fetch.sigdata.<hash>` begins
  with the zstd magic `28 b5 2f fd`. Keys: `task`, `basehash_ignore_vars`,
  `taskhash_ignore_tasks`, `taskdeps`, `basehash`, `gendeps`, `varvals`, and with a task
  hash `runtaskdeps`, `runtaskhashes`, `file_checksum_values`, `taint`, `unihash`.
  sous-chef has no zstd decoder (no new dependency), so it reads none of this itself.
- **Names.** In the stamps directory `<STAMP>.<task>.sigdata.<unihash>` (with a task hash)
  or `.sigbasedata.<basehash>`, `STAMP = "${STAMPS_DIR}/${MULTIMACH_TARGET_SYS}/${PN}/${PV}"`,
  `STAMPS_DIR ?= "${TMPDIR}/stamps"`; in the sstate cache `<SSTATE_PKG>.siginfo` (the hash
  after the last `:`, before `_`; **seen live**: `sstate:curl:armv7at2hf-neon-oe-linux-gnueabi:8.19.0:r0:armv7at2hf-neon:14:<hash>_package.tar.zst.siginfo`,
  and in the stamps directory `8.19.0.do_configure.sigdata.<hash>`). `find_siginfo` globs the stamps directory first
  (`MULTIMACH_TARGET_SYS`, `PV`, `PR` as `*`), then the sstate cache.
- **`bitbake-diffsigs -t <pn> <task>`** (`do_` added when missing) takes the two newest
  signatures by mtime; with one it prints `ERROR: Only one matching sigdata file found for
  the specified task (<pn> <task>)` and exits 1; with none `No sigdata files found
  matching <pn> <task>`. `-c never` turns colours off (default `auto`). It starts a
  config-only tinfoil; it does not run tasks. `-s <from> <to>` picks signatures by hash.
- **`compare_sigfiles` output** (the same messages on 2.0, 2.8 and 2.18): `basehash_ignore_vars
  changed from ...`, `taskhash_ignore_tasks changed from ...`, `Task dependencies changed
  from:\n<list>\nto:\n<list>`, `basehash changed from A to B`, `List of dependencies for
  variable X changed from '...' to '...'` (+ `changed items: ...`), `Dependency on
  variable X was added`, `Dependency on Variable X was removed` (capital V), `Variable X
  value changed:` followed by a unified diff (a value with a newline) or a word diff
  `"a [-old-] {+new+}"` (a value with a space; `(whitespace changed)` when only spacing
  did), else `Variable X value changed from 'A' to 'B'`; `Checksum for file F changed
  from A to B`, `Dependency on checksum of file F was added/removed`, `runtaskdeps
  changed:`, `Number of task dependencies changed`, `Dependency on task T was added/removed
  with hash H`, `Hash for task dependency T changed from A to B`, `Taint (by
  forced/invalidated task) changed from A to B` (`nostamp:` shown as `nostamp(uuid4):`).
  Varvals are **unexpanded** values. When a dependency's hash changed and the recursion
  callback finds both signatures, the output so far is **replaced** by that line plus the
  dependency's own comparison, each line indented by four spaces (`recursecb` in
  `bitbake-diffsigs`), and the loop stops: so the deepest lines are the root cause. A
  failed lookup prints `Unable to find matching sigdata for <key> with hash(es) ...`.
- **Task names.** 2.8 and 2.18: `runtaskdeps` / `runtaskhashes` keys are `<pn>:<task>` or
  `mc:<mc>:<pn>:<task>` (`build_pnid`). 2.0 (Kirkstone): recipe file ids shortened by
  `clean_basepath` to `<dir>/<file>.bb:<task>`, with `:virtual:<class>...` (and
  `:mc:<name>`) after the task for a variant.
- **Confirmed on a real build** (y1-build, 2026-11-18; `tests/fixtures/outputs/live/y1-build/sigs/`,
  `tests/live_build.rs`): after curl was built, then rebuilt with `EXTRA_OECONF:append = "
  --disable-dict"` from a scratch bbappend, `bitbake-diffsigs -c never -t curl do_configure`
  printed `basehash changed from A to B` and `Variable EXTRA_OECONF value changed:` followed
  by a **unified diff**: `@@ -1,4 +1,4 @@`, the whole old
  value on one `-` line, the whole new one on one `+` line, then context lines `
  PACKAGECONFIG{gnutls} = Unset` ... `PACKAGECONFIG{openssl} = Set` (one space first); no
  `---` / `+++` header. Why a unified diff (y3-leftovers, read in BitBake 2.18.0; the y1
  text said "the value starts with a newline", which it does not: the continuation lines
  of `EXTRA_OECONF = " \` are joined without one): `bb.data.build_dependencies`
  (`handle_contains`) stores a value whose python calls `bb.utils.contains` /
  `contains_any` / `filter` (the words `codeparser.py` records as `contains`) with one
  `\n<VAR>{<word>} = Set|Unset` line per word appended, here the four words of curl's
  `bb.utils.filter('PACKAGECONFIG', 'gnutls mbedtls openssl schannel', d)`; and
  `siggen.compare_sigfiles` prints a changed value as `difflib.unified_diff` whenever the
  old or new value holds a newline (the first two header lines cut). Its default three
  lines of context are why the hunk is `-1,4` and `PACKAGECONFIG{schannel}`, the fifth
  line, is not shown. `-t curl do_compile` printed `Hash for task dependency
  curl:do_configure changed from A to B` and that comparison indented by four spaces;
  `do_install` two levels (eight spaces). Before the change: `ERROR: Only one matching
  sigdata file found for the specified task (curl do_configure)` on stderr. The client's own
  lines come first on stdout: `NOTE: Starting bitbake server...`, or, when the previous
  client's server had not exited yet (a second `bitbake-diffsigs` 3 s after the first),
  `NOTE: Reconnecting to bitbake server...` and `NOTE: Retrying server connection (#1)...
  (<time>)` lines (seven seen). Stamp names: `<PV>.<task>.<taskhash>` (empty) and
  `<PV>.<task>.sigdata.<hash>` in `tmp/stamps/<MULTIMACH_TARGET_SYS>/<PN>/`, both kept for
  each run (the old ones stay, so two sigdata files exist after the rebuild); `do_packagedata`'s
  stamp has the `stamp-extra-info` suffix (`.<taskhash>.dogbonedark`, `MACHINE`) but its
  sigdata file has none; the noexec `do_build` has a stamp and no sigdata file. No change
  reached curl through a dependency's hash in this round (none of curl's dependencies
  changed); real-checks did that (next item).
- **A change through a dependency's hash, confirmed on a real build** (real-checks,
  2026-11-20; `tests/fixtures/outputs/live/real-checks/sigs/`): `CFLAGS:append:class-target
  = " -O1"` in a scratch `zlib_%.bbappend`, curl rebuilt (only zlib's 8 and curl's 11 tasks
  ran). `bitbake-diffsigs -c never -t curl do_configure` printed five nested `Hash for task
  dependency` lines, `curl:do_prepare_recipe_sysroot` (the task that depends on
  `zlib:do_populate_sysroot`: `do_prepare_recipe_sysroot[deptask] = "do_populate_sysroot"`,
  OE-core `staging.bbclass`),
  `zlib:do_populate_sysroot`, `zlib:do_install`, `zlib:do_compile`, `zlib:do_configure`,
  then at 20 spaces `basehash changed` and `Variable CFLAGS value changed:` with the word
  diff `"${TARGET_CFLAGS} -D_REENTRANT -fPIE {+-O1+}"` (the value with the `:append`
  applied, unexpanded). `do_compile` one level more, `do_install` two. **The recursion hides
  a task's own change**: `compare_sigfiles` (2.18 `siggen.py`, at the `recursecb` call)
  does `output = [output[-1]] + recout; break` when a dependency's comparison is found, so
  what it had found for the task itself (its `basehash`, its variables) is dropped. Seen:
  `-t zlib do_compile` printed only `Hash for task dependency zlib:do_configure changed` and
  that comparison, although zlib's `do_compile`, `do_install` and `do_populate_sysroot`
  each had their own basehash changed (the sigdata files read with Python's
  `compression.zstd`: `basehash c5321af4c3` -> `6fa9a314e7` for `do_compile`, `CFLAGS` in
  each task's `varvals`, `sigdata-basehashes.out`); curl's tasks' basehashes were
  unchanged. So the output says whether the task's own inputs changed only when no
  dependency's hash changed. A `Taint ... changed` line is appended after that loop, so it
  can follow a recursion at depth 0. Side observations: a `zlib_%.bbappend` applies to
  `zlib-native` and `nativesdk-zlib` too (the bbappend matches the recipe file, and
  `BBCLASSEXTEND` variants are parsed from it), so an unconditional `CFLAGS:append` changed
  the signatures of most native recipes (a dry run wanted 83 sstate objects, 0 found); and
  **a dry run (`bitbake -n`) is not free of side effects**: `RunQueueExecute.__init__` (2.18
  `runqueue.py`) fires `StaleSetSceneTasks` for every setscene task whose stamps do not
  match its current hash, with no `dry_run` check, and OE-core's
  `sstate_eventhandler_stalesstate` (`sstate.bbclass`) uninstalls those tasks' outputs from
  `TMPDIR` (`sstate_clean_manifest`, stamps removed: "Removing 11 stale sstate objects for
  arch dogbonedark..."); the sstate cache is not touched, and the next real build restored
  them from it.

### Package data

What the `pkgdata` tool reads (x4). Read in OE-core Wrynose `33a6bd6c`
(`meta/lib/oe/packagedata.py` `emit_pkgdata`, `read_pkgdatafile`;
`meta/classes-global/package.bbclass` `PKGDATA_VARS`, `emit_pkgdata[dirs]`;
`scripts/oe-pkgdata-util`; `meta/conf/bitbake.conf`), with `git show` on `scarthgap`
(the same `packagedata.py` / `package.bbclass`) and `kirkstone` (`emit_pkgdata` in
`meta/classes/package.bbclass`, the same format). **Confirmed on a real build** (y1-build,
2026-11-18: `bitbake curl` on the kas build, BitBake 2.18.0, OE-core `33a6bd6c`; samples in
`tests/fixtures/outputs/live/y1-build/`, test `tests/live_build.rs`): `PKGDATA_DIR` is
`<build>/tmp/pkgdata/dogbonedark` (static value = `bitbake-getvar --value PKGDATA_DIR`);
`runtime/<pkg>` has the lines and `PKGSIZE` (the sum of the `FILES_INFO` sizes, symlinks
counted by their own size, e.g. `/usr/lib/libcurl.so.4` 16) as below; `debian.bbclass`
renamed `libcurl` (`PKG:libcurl: libcurl4`, `runtime-reverse/libcurl4 -> ../runtime/libcurl`);
`RPROVIDES:libcurl:  libcurl (=8.19.0)` (two spaces; the `:\s+` of `read_pkgdatafile` eats
both) gives `runtime-rprovides/libcurl/libcurl`, the directory named without the version
constraint; empty packages (`curl-staticdev`, `curl-locale`) have a `runtime/` file but no
`.packaged` and no `runtime-reverse/` link. The one escaped name of the build
(ca-certificates, `F\\u0151tan\\u00fas...` in the file, `Főtanúsítvány` on disk) prints
as `Főtanús...` in `oe-pkgdata-util find-path` and `list-pkg-files`, as described
below. `find-path` prints in `os.walk` order (not sorted). Besides the files below the
directory also holds `extended/` and `debugsources/` (zstd, not read).

- **Where.** `PKGDATA_DIR = "${TMPDIR}/pkgdata/${MACHINE}"` (`bitbake.conf`), filled by
  `do_packagedata`'s sstate (`sstate-outputdirs = "${PKGDATA_DIR}"`).
- **Files.** `<pn>`: `PACKAGES: <list>`. `runtime/<pkg>`: for each `PKGDATA_VARS` word
  (`PN PE PV PR PKGE PKGV PKGR LICENSE DESCRIPTION SUMMARY RDEPENDS RPROVIDES RRECOMMENDS
  RSUGGESTS RREPLACES RCONFLICTS SECTION PKG ALLOW_EMPTY FILES CONFFILES FILES_INFO
  PACKAGE_ADD_METADATA pkg_postinst pkg_postrm pkg_preinst pkg_prerm`, the same on all
  three) `write_if_exists` writes `VAR:<pkg>: value` when `VAR:<pkg>` is set, else `VAR:
  value` when `VAR` is set, else nothing; then `FILERPROVIDESFLIST`, `FILERPROVIDES:<file>`,
  `FILERDEPENDSFLIST`, `FILERDEPENDS:<file>`, and `PKGSIZE:<pkg>: <bytes>` (hard links
  counted once). `PKG:<pkg>` is always set (to `<pkg>` when nothing renamed it).
  `FILES_INFO:<pkg>` is `json.dumps({"/path": st_size}, sort_keys=True)` (paths relative to
  the package root with a leading `/`; ASCII, non-ASCII as `\uXXXX`). Values are encoded
  with `codecs.getencoder("unicode_escape")` and decoded with the matching decoder
  (`read_pkgdatafile`: each line matching `(^.+?):\s+(.*)`), so a backslash, a newline or
  the `\u` of the JSON are written escaped (`\\u00e9`, `\\"`, `\n`). `runtime/<pkg>.packaged`
  (empty) when the package root is not empty or `ALLOW_EMPTY` is `1`; only then the symlink
  `runtime-reverse/<PKG:pkg>` -> `../runtime/<pkg>`. For each word of `RPROVIDES:<pkg>`
  (else `RPROVIDES`) the symlink `runtime-rprovides/<word>/<pkg>`. Also
  `extended/<pkg>.json.zstd` (per-file sizes and debug sources): zstd, not read.
  Multilib / allarch variants add `<variant>-<pn>` files and `runtime/<variant>-<pkg>`
  files holding only `PKG:<variant>-<pkg>: <pkg>`.
- **`oe-pkgdata-util`** (Wrynose; Kirkstone differs only in error messages and in checking
  `os.path.exists` instead of a non-empty `runtime-rprovides/<name>`): `find-path` walks
  `runtime/`, `json.loads` the raw `FILES_INFO:` value (**not** unicode-escape decoded) and
  prints `<pkg>: <path>` for each path matching `fnmatch.fnmatchcase`; `list-pkg-files -p
  <pkg>` reads `runtime-rprovides/<pkg>/` entries, else `runtime/<pkg>` (`-r`: by runtime
  name via `runtime-reverse/`); `lookup-recipe <pkg>` reads `runtime-rprovides/<pkg>/`
  entries (printing `<pkg> is in the RPROVIDES of <f>:` for each other one), else
  `runtime-reverse/<pkg>`, and prints the `PN:` line; `package-info` prints
  `<pkg> [PKGE:]PKGV[-PKGR] PN [PE:]PV[-PR] PKGSIZE`; `list-pkgs -p <pn>` reads `<pn>`'s
  `PACKAGES` and keeps those with a `.packaged` marker.

### `bitbake -e` output

Confirmed against real output of BitBake 2.18.0 (`bitbake -e curl` on the live
environment, kas 5.5, OE-core `33a6bd6`; trimmed copy in
`tests/fixtures/outputs/envdump/`) and against the code that writes it in that BitBake:
`lib/bb/cooker.py` `showEnvironment`, `lib/bb/data.py` `emit_var` / `emit_env`,
`lib/bb/data_smart.py` `IncludeHistory.emit` / `VariableHistory.emit` and the `op` names
recorded by `lib/bb/parse/ast.py`, `data_smart.py` and `data.py`. The parser is
`bitbake::envdump`. In order:

1. **Leading noise.** Whatever ran first prints before the dump. Through `kas shell`:
   kas's log lines (`2026-11-17 16:28:01 - INFO     - kas 5.5 started on ...`, one per
   repository, `To start the default build, run: ...`); then the cooker's `NOTE:
   Reconnecting to bitbake server...`, `Loading cache...done.`, `Loaded 0 entries from
   dependency cache.`, `Parsing recipes...done.`, `Parsing of N .bb files complete ...` and
   `NOTE: Resolving any missing task queue dependencies`. A job captures stdout and stderr
   together, so these are interleaved as printed.
2. **Include history**: `#`, `# INCLUDE HISTORY:`, `#`, then one `# <file>` per
   configuration file, indented two spaces per level, with ` includes:` after a file that
   includes others. Paths are as BitBake opened them: absolute and not normalised
   (`.../build/../openembedded-core/meta/conf/layer.conf`), or relative to `BBPATH` for
   files found there (`conf/site.conf`). Classes inherited globally are part of it.
3. **Variables**: every key that is not a function (`func` flag), sorted by name, each as a
   block. Keys starting `__` are left out. Override variants are separate keys and blocks
   (`ABIEXTENSION:class-crosssdk`, `T:task-clean`, `FILES:curl`), and names may hold `:`,
   `-`, `.`, `/` (`PREFERRED_PROVIDER_virtual/kernel`).

   ```
   #
   # $FILE_LAYERNAME [2 operations]
   #   set /…/build/../openembedded-core/meta/conf/bitbake.conf:801
   #     [_defaultval] "config"
   #   set cookerdata.py:513 [_parse_recipe]
   #     "core"
   # pre-expansion value:
   #   "core"
   FILE_LAYERNAME="core"
   ```

   - The header is `# $NAME` with one operation and `# $NAME [N operations]` with more
     (never `[1 operations]`). A variable without history prints `#   [no history
     recorded]`, `#`, `#   "<value>"` instead of operations.
   - Each operation is `#   <op> <file>:<line>`, then `#     ` and the detail in double
     quotes, prefixed with `[<flag>] ` for a flag operation. The detail is the value as
     written in the statement (`+= "x"` records `x`), not the result. Multi-line details
     continue on lines starting `#     `. Nothing inside the quotes is escaped.
   - When python code recorded the operation (`d.appendVar`, `expandKeys`, the cooker),
     the file is only a basename and ` [<function>]` follows the line number
     (`append base.bbclass:508 [appendVar]`, `rename from FILES:${PN} data.py:97
     [expandKeys]`).
   - Operation names seen: `set` (`=`, `setVar`), `set?` (`?=`), `immediate` (`:=`),
     `append` (`+=`, or `appendVar` / `appendVarFlag`, which add no space), `prepend`,
     `postdot` (`.=`), `predot` (`=.`), `:append`, `:prepend`, `:remove` (the override
     operators; with a condition `:append[class-target]` for `VAR:append:class-target`),
     `exported` (`export VAR`, a set of the `export` flag), `del`, `delFlag`, `rename from
     <old key>`, `rename (to)`, `from env` and `auto env export` (inherited from the
     environment BitBake started in). `??=` is not an operation of its own: it is `set`
     of the flag `_defaultval` (`_defaultval_flag_<f>` for `VAR[f] ??=`).
   - Flag operations (`[doc]`, `[vardeps]`, `[sha256sum]`, `[export]`, `[unexport]`,
     PACKAGECONFIG options) are part of the same history. No final flag value is printed.
   - The base block repeats each override variant's operations, prefixed
     `override[<override>]:` (`override[class-native]:set`, `override[curl-dbg]:rename
     from ALLOW_EMPTY:${PN}-dbg`); the variant also has its own block. The variable's own
     operations come first, in the order they ran.
   - `# pre-expansion value:` and `#   "<value>"` follow only with more than one
     operation. The value is the unexpanded one; continuation lines start with `#` alone
     (no spaces), and an unset value prints `"None"`.
   - The final line is `NAME="<value>"`, or `export NAME="<value>"` when the `export` flag
     is set (`AR`, `PWD`, `systemd_unitdir`). The value is expanded; `"`, backtick and `$`
     are escaped with a backslash and each newline becomes ` \` plus a newline (backslashes
     are not escaped). **`unset NAME` means the `unexport` flag is set** (`SHELL`), not that
     the variable is unset; no value is printed then. **A variable whose value is `None`
     prints no final line at all**: only flags were set (`ALTERNATIVE`, `[doc]` only), or
     every value operation was conditional (`ALLOW_EMPTY`, only package overrides).
   - A variable whose expansion raised prints `# expansion of NAME threw <Error>:
     <message>` and no block (not seen in the recording; from `emit_var`).
4. **Shell functions**, sorted, directly after the last variable (no `#` before them):
   `# line: <n>, file: <file>`, `NAME() {`, the expanded body, `}`, a blank line. An
   `EXPORT_FUNCTIONS` stub has `# line: 1, file: autogenerated`. Functions have no history
   block, and names containing `-`, `.`, `+`, `{` or `}` are not printed.
5. **Python functions**, sorted, last: a blank line, `python NAME () {`, the body as
   stored, `}` (on the body's last line when the body does not end with a newline), a
   blank line. No location is printed. Anonymous python is printed under its mangled name
   (`__anon_<line>_<path with / . - as _>`), so these names encode the absolute path.

## Running BitBake

Checked 2026-11-17 against bitbake `master` (`lib/bb/main.py`, `lib/bb/cooker.py`,
`lib/bblayers/query.py`) and OE-core `master` (`scripts/lib/devtool/standard.py`,
`scripts/lib/devtool/build.py`); the devtool positionals were also checked on OE-core
`kirkstone` (`standard.py`), where they are the same.

- **Older BitBake (acc-releases, 2026-11-19).** `bitbake-layers show-layers` on BitBake 2.0
  prints the layer directory's basename in its first column (`bblayers/query.py`
  `get_layer_name`: `os.path.basename(layerdir)`), on 2.8 and later the collection name.
  BitBake 2.0 does not parse on python 3.14: `asyncrpc/serv.py` `serve_as_process` starts the
  hash equivalence server through `multiprocessing`, whose default start method there
  (`forkserver`) pickles the process target, a local function (`_pickle.PicklingError`);
  with python 3.12 it parses. BitBake 2.8 parses on 3.14.
- `bitbake` options: `-k` / `--continue` (`dest="halt"`, store_false: "Continue as much as
  possible after an error"), `-f` / `--force` ("Force the specified targets/task to run
  (invalidating any existing stamp file)"), `-c` / `--cmd` (the task, e.g. `compile`),
  `-e` / `--environment` ("Show the global or per-recipe environment"). The cooker adds
  `do_` to a task that lacks it (`buildTargets`: `if not task.startswith("do_"): task =
  "do_%s" % task`), so `-c compile` and `-c do_compile` are the same; the tool passes the
  short form.
- `bitbake-layers` (`lib/bblayers/query.py`) registers `show-layers` (no arguments),
  `show-overlayed` (options `-f`, `-s`, `--mc` only), `show-recipes` (`pnspec`,
  `nargs='*'`, optional; options `-f -r -m -i -l -b --mc --show-variants`), `show-appends`
  (`pnspec`, `nargs='*'`, optional; `--mc`) and `show-cross-depends`. The tool passes at most
  one `pnspec`, and only to `show-recipes` and `show-appends`.
- `devtool`: `modify <recipename> [srctree]` (`srctree` is `nargs='?'`; the tool never
  passes it, so devtool uses its default under the workspace), `status` (no positionals),
  `reset [recipename...]` (`nargs='*'`; with none it requires `-a`/`--all`, which the tool
  does not offer, so the tool requires a target), `finish <recipename> <destination>`
  (both required; destination is "Layer/path to put recipe into", which may be a layer
  name from `bblayers.conf`; the tool accepts only the name of a writable workspace
  layer), `build <recipename>` (`build.py`; required; options `-s`, `-c` not offered).
- **Server and cancel** (settled on the live environment, BitBake 2.18.0, kas build of yocto-kiss): the
  server started by a job (`bitbake-server decafbad ...`, two processes) is re-parented
  away from the job and runs in its own session and process group, so a cancel, which
  terminates the job's group, does not reach it. It was still running (and parsing) right
  after the cancel and exited by itself about 3 s later ("No timeout, exiting.",
  "Exiting as we could obtain the lock"), because with `BB_SERVER_TIMEOUT` unset the server
  leaves once its client is gone. With `BB_SERVER_TIMEOUT` set it would stay (not tried).
  **During a build** (y1-build, `bitbake curl` from the `bitbake` tool, cancelled 22 s in,
  in `do_configure`) the server does **not** stop when its client is killed: the
  cookerdaemon log has `Disconnecting Client` at the cancel, and the server went on
  scheduling (`do_compile` with `make -j 16`, then `do_install` to
  `do_create_package_spdx`) until the build was complete 20 s later, then "No timeout,
  exiting.". What stops it is the client's own interrupt handling (`ui/knotty.py`): on the
  first SIGINT (`KeyboardInterrupt`) it prints "Keyboard Interrupt, closing down..." and
  sends `stateShutdown` (no new tasks), on the second "Second Keyboard Interrupt,
  stopping..." and `stateForceShutdown` (running tasks killed: `NOTE: Sending SIGTERM to
  remaining 1 tasks`, logged by `bin/bitbake-worker`), and it exits once the server
  reports the end (`Execution was interrupted, returning a non-zero exit code.`). Live: two
  SIGINTs 1 s apart, the client gone 3.6 s after the first, the server 1 s after it. A
  SIGTERM to the client has no such handler (neither `ui/knotty.py` nor `main.py` installs
  one; `sigterm_exception` in `cooker.py` is the server's).
  **Through `kas shell`** (y3-leftovers, kas 5.5, read in `kas.py`, `plugins/shell.py`,
  `libkas.py`, and run live): kas runs the command as `subprocess.call([$SHELL, "-c",
  cmd])` and stays its parent; its SIGINT and SIGTERM handlers are registered on its
  asyncio loop (`register_signal_handlers`: `loop.add_signal_handler`, so the Python-level
  handler only wakes the loop), and the loop does not run while `subprocess.call` waits,
  so kas neither dies nor kills its child on Ctrl-C: the interrupt reaches the shell and
  BitBake through the process group, and kas logs `Shell returned non-zero exit status`
  once the command has ended. A kas-mode cancel from the `bitbake` tool (job group = kas;
  the shell `exec`ed `bitbake`: its parent was kas in `ps`) stopped `bitbake curl` in
  `do_configure` in 3.4 s with the same knotty lines, and no BitBake process was left a
  second later. kas also copies `SSTATE_DIR`, `SSTATE_MIRRORS`, `BB_HASHSERVE_DB_DIR`,
  `BB_HASHSERVE`, `BB_HASHSERVE_UPSTREAM`, `DL_DIR` and **`TMPDIR`** from its own
  environment into the build environment and adds them to `BB_ENV_PASSTHROUGH_ADDITIONS`
  (`get_build_environ`), so a `TMPDIR` set for any other reason becomes BitBake's
  `TMPDIR`: seen live, a kas-mode job started from a server whose `TMPDIR` was a scratch
  directory ran curl's `cleanall` and build there (721 MB restored from sstate,
  `saved_tmpdir` naming it). OE-core's passthrough list (`scripts/oe-buildenv-internal`,
  `BB_ENV_PASSTHROUGH_ADDITIONS_OE`) has none of the seven, but the other modes can still
  pass `TMPDIR` on (next section), so since z1-env every mode removes it from the first
  process it starts (`STRIPPED_ENV`).
- **A second client** (settled on the live environment): while `bitbake -e curl` ran, `bitbake-layers
  show-layers` started in a second shell printed `NOTE: Reconnecting to bitbake server...`,
  **waited**, and completed normally (exit 0) half a second after the first client
  finished. `lib/bb/main.py`: a client that finds `bitbake.lock` taken connects to the
  running server's socket, retrying up to 8 times (5 s apart after the fourth try), then
  fails with "Unable to connect to bitbake server, or start one" (that failure was not
  observed). The tool still runs one job at a time.

### The environment BitBake takes from its caller

Read 2026-11-19 (z1-env) in BitBake 2.18.0 (`lib/bb/utils.py` `preserved_envvars`,
`preserved_envvars_exported`, `approved_variables`, `filter_environment`,
`clean_environment`; `lib/bb/data.py` `inheritFromOS`; `lib/bb/main.py`;
`lib/bb/cookerdata.py`; `lib/bb/cooker.py` `updateConfigOpts`), compared with `git show`
on the `2.0` (Kirkstone) and `2.8` (Scarthgap) branches; OE-core Wrynose
`scripts/oe-buildenv-internal` (and `kirkstone`, `scarthgap`), `meta/conf/bitbake.conf`;
bitbake-setup 2.19.0 `__main__.py` (`_prepend_passthrough_to_init_build_env`) and the live
setup's `init-build-env`; kas 5.5 `libkas.py` `get_build_environ`, `context.py`
`setup_initial_environ`, `libcmds.py` `SetupHome`, `plugins/shell.py`.

- **What BitBake keeps.** The client calls `bb.utils.clean_environment()` before it starts
  or contacts the server (`main.py` `setup_bitbake`). Unless `BB_PRESERVE_ENV` is set, it
  deletes from `os.environ` every variable not in `approved_variables()`: the words of
  `BB_ENV_PASSTHROUGH` (plus that name) when it is set, else `preserved_envvars()`
  (`BBPATH`, `BB_PRESERVE_ENV`, `BB_ENV_PASSTHROUGH_ADDITIONS` and the exported
  `BB_TASKHASH`, `HOME`, `LOGNAME`, `PATH`, `PWD`, `SHELL`, `USER`, `LC_ALL`, `BBSERVER`),
  then the words of `BB_ENV_PASSTHROUGH_ADDITIONS` (plus that name). With
  `BB_PRESERVE_ENV`, every variable is approved.
- **What becomes a BitBake variable.** `cookerdata.py` (`CookerDataBuilder.__init__`) keeps
  the whole original environment as `BB_ORIGENV` and calls `inheritFromOS(basedata,
  savedenv, approved_variables())`: each approved variable present in the environment is
  set in the datastore (`op = 'from env'`, before any configuration file is parsed), the
  `preserved_envvars_exported` ones also flagged `export`. A configuration `?=` (`TMPDIR ?=
  "${TOPDIR}/tmp"`, `bitbake.conf:405`; `DL_DIR ?=`, `SSTATE_DIR ?=`) does not replace a
  value that is already set, so an imported value wins over those defaults; a plain `=`
  replaces it. The server takes the client's environment again on each connection
  (`cooker.py` `updateConfigOpts`, the same `approved_variables()` filter). `BB_ORIGENV` is
  read only for named variables (`PATH` in `base.bbclass` `setup_hosttools_dir`, the
  fetcher's `FETCH_EXPORT_VARS`, `DISPLAY` in `testimage.bbclass`, the terminal class).
- **Versions.** 2.18.0 and 2.8 have the same lists and functions; 2.0 (Kirkstone) also has
  `BB_ENV_PASSTHROUGH` itself in `preserved_envvars()`. `inheritFromOS`,
  `approved_variables` and `filter_environment` are otherwise identical on all three.
- **What each mode adds to `BB_ENV_PASSTHROUGH_ADDITIONS`.** `oe-init-build-env`
  (init-script mode, and bitbake-setup mode, whose `init-build-env` sources it): the
  caller's own `BB_ENV_PASSTHROUGH_ADDITIONS` plus `BB_ENV_PASSTHROUGH_ADDITIONS_OE` =
  `MACHINE DISTRO TCMODE TCLIBC HTTP_PROXY http_proxy HTTPS_PROXY https_proxy FTP_PROXY
  ftp_proxy FTPS_PROXY ftps_proxy ALL_PROXY all_proxy NO_PROXY no_proxy SSH_AGENT_PID
  SSH_AUTH_SOCK BB_SRCREV_POLICY SDKMACHINE BB_NUMBER_THREADS BB_NO_NETWORK PARALLEL_MAKE
  GIT_PROXY_COMMAND SOCKS5_PASSWD SOCKS5_USER SCREENDIR STAMPS_DIR BBPATH_EXTRA
  BB_SETSCENE_ENFORCE BB_LOGCONFIG` (the same list on Kirkstone, Scarthgap and Wrynose); it
  also sets `BUILDDIR` and `BBPATH` from its argument and prepends BitBake's `lib` to
  `PYTHONPATH`. bitbake-setup's `init-build-env` adds the configuration's
  `bb-env-passthrough-additions` (none in the live setup; the manual's example has `DL_DIR
  SSTATE_DIR`). kas builds the environment from scratch (it sources `oe-init-build-env`
  with only `PATH` set, keeps its output, then copies a short list from its own
  environment): it appends `SSTATE_DIR SSTATE_MIRRORS BB_HASHSERVE_DB_DIR BB_HASHSERVE
  BB_HASHSERVE_UPSTREAM DL_DIR TMPDIR` and the kas files' `env` keys to the additions and
  copies those, `SSH_AUTH_SOCK`, `SHELL`, `TERM`, `GIT_PROXY_COMMAND`, `NO_PROXY`,
  `http_proxy`, `https_proxy`, `ftp_proxy`, `no_proxy`, `BB_NUMBER_THREADS` and
  `PARALLEL_MAKE` from its own environment when set; `HOME` is its own temporary
  directory (`SetupHome`). In **initialised** mode the shell sous-chef was started from set
  the additions: a `kas shell` lists `TMPDIR` in them even when `TMPDIR` is not set
  (`tests/fixtures/outputs/live/kas-shell-env.txt`), so a `TMPDIR` set later, by whatever
  started sous-chef, is taken.

**Collisions**: variables BitBake can take from sous-chef's environment that also have a
common meaning unrelated to the build. Only names that both reach BitBake and mean
something else outside it are stripped (`STRIPPED_ENV`, `src/bitbake/env.rs`).

| Name | Reaches BitBake as a variable | Unrelated meaning | Harm | Stripped |
|---|---|---|---|---|
| `TMPDIR` | kas: always (kas copies it and adds it to the additions); initialised from a `kas shell`: always (the shell's additions list it); init-script, bitbake-setup, initialised otherwise: when `BB_ENV_PASSTHROUGH_ADDITIONS` / `BB_ENV_PASSTHROUGH` in sous-chef's environment, or a bitbake-setup configuration, names it, or with `BB_PRESERVE_ENV` | POSIX temporary directory, set for a process's scratch files (a sandbox, a CI runner, the live checks) | beats `TMPDIR ?= "${TOPDIR}/tmp"`: work directories, stamps, sysroots, deploy move there (seen live, y3-leftovers) | **yes** |
| `TMP`, `TEMP` | never in kas; otherwise only with `BB_PRESERVE_ENV` (on no list) | temporary directory | none: no OE variable of that name | no |
| `BUILDDIR` | never imported (on no list); init-script and bitbake-setup set it from the build directory, kas from scratch | build directory of other build systems (Makefiles, Debian) | none in BitBake; in initialised mode it is how sous-chef detects the build shell | no |
| `BBPATH` | every mode (preserved), but `oe-init-build-env` sets it (init-script, bitbake-setup) and kas builds it | none | in initialised mode the user's build shell set it on purpose | no |
| `CC`, `CXX`, `CFLAGS`, `CPPFLAGS`, `LDFLAGS` | only with `BB_PRESERVE_ENV` | host compiler settings | none: OE assigns them with `=` (`gcc.bbclass` `CC = ...`, `bitbake.conf` `export CFLAGS = "${TARGET_CFLAGS}"`) | no |
| `LD_LIBRARY_PATH` | only with `BB_PRESERVE_ENV`; deleted by `clean_environment` before the cooker starts | dynamic loader path | acts on bash, kas and BitBake's Python before the cleaning exactly as in the user's shell; same meaning, no BitBake meaning | no |
| `PYTHONPATH` | only with `BB_PRESERVE_ENV`; `oe-init-build-env` prepends BitBake's `lib`, kas builds it from scratch | Python module path | as `LD_LIBRARY_PATH`: same meaning for BitBake's Python as for any other | no |
| `HOME` | init-script, bitbake-setup, initialised (preserved, exported); kas: replaced by kas's own | the user's home | same meaning | no |
| `PATH`, `PWD`, `SHELL`, `USER`, `LOGNAME`, `LC_ALL` | every mode except where kas sets its own (preserved) | same meaning | none | no |
| proxies, `SSH_AUTH_SOCK`, `SSH_AGENT_PID`, `GIT_PROXY_COMMAND`, `SOCKS5_*`, `SCREENDIR` | init-script, bitbake-setup, initialised from those (OE additions); kas copies some | same meaning: passed so that fetches and terminals work | none | no |
| `MACHINE`, `DISTRO`, `TCMODE`, `TCLIBC`, `SDKMACHINE`, `BB_NUMBER_THREADS`, `PARALLEL_MAKE`, `BB_NO_NETWORK`, `BB_SRCREV_POLICY`, `STAMPS_DIR`, `BBPATH_EXTRA`, `BB_SETSCENE_ENFORCE`, `BB_LOGCONFIG`, `BBSERVER` | OE additions / preserved | BitBake's own | BitBake's documented workflow | no |
| `DL_DIR`, `SSTATE_DIR`, `SSTATE_MIRRORS`, `BB_HASHSERVE*` | kas (copied, added); others when the additions name them | BitBake's own | BitBake's documented workflow (shared download and sstate directories) | no |
| `BB_ENV_PASSTHROUGH`, `BB_ENV_PASSTHROUGH_ADDITIONS`, `BB_PRESERVE_ENV` | every mode except kas (which builds its own) | BitBake's own | the user's control over this very filter | no |
| a kas file's `env` keys | kas (copied, added) | whatever the project chose | the project's own choice | no |

**What sous-chef does** (`BbEnv::command`): every command it starts (`bitbake`,
`bitbake-layers`, `bitbake-getvar`, `bitbake-diffsigs`, `devtool`, `oe-pkgdata-util`)
gets the server's environment without the `STRIPPED_ENV` names, in all four modes. The
name is removed from the first process (kas, the `bash` that sources the init script, or
the program itself in initialised mode); none of `oe-init-build-env`, bitbake-setup's
`init-build-env` or kas sets `TMPDIR`, so nothing after it can bring it back. In
**initialised** mode it is removed too: that mode is detected from `BUILDDIR` / `BBPATH`
(and `bitbake` on `PATH`), which the build shell sets; `TMPDIR` is set by none of the
three ways to make that shell, so when the server has one it came from whatever started
the server (a sandbox, a profile, a CI runner), while a `kas shell` would still hand it to
BitBake through its additions. `git` (`src/gitcmd.rs`) keeps its environment: it reads
`TMPDIR` only as the temporary directory. `[bitbake] pass_env = ["TMPDIR"]` keeps a name
in the commands' environment; what BitBake then does with it is the mode's own rule
above: kas always hands it on, the other modes only when `BB_ENV_PASSTHROUGH_ADDITIONS`
(the caller's, a bitbake-setup configuration's, a `kas shell`'s) names it or with
`BB_PRESERVE_ENV`.

**Live check** (z1-env, 2026-11-19, the yocto-kiss kas build directory, BitBake 2.18.0, kas
5.5): `sous-chef serve` started with `TMPDIR=runs/z1-env/tmp-<mode>` in kas mode,
init-script mode (`init_script` = OE-core's `oe-init-build-env`, and
`BB_ENV_PASSTHROUGH_ADDITIONS=TMPDIR` in the server's environment, so BitBake would have
taken it) and initialised mode (started from a shell that had
`BB_ENV_PASSTHROUGH_ADDITIONS=TMPDIR`, as a `kas shell` has, then sourced
`oe-init-build-env`). In each, `status` showed the `bitbake_env` row; `bitbake op=task
target=curl task=configure args=["force"]` (`bitbake -c configure -f curl`) succeeded and
wrote `build/tmp/work/armv7at2hf-neon-oe-linux-gnueabi/curl/8.19.0/temp/log.do_configure.*`
and the stamp in `build/tmp/stamps/`; `bitbake-getvar -r curl --value TMPDIR`, run through
`BbEnv::output` from a process with the same environment, printed `.../yocto-kiss/build/tmp`;
the `TMPDIR` directories stayed empty. The bitbake-setup mode was not run live (its build
directory is another one); the tests run all four modes with the fake BitBake
(`tests/bitbake_pass_env.rs`).

## Build environments

How a shell gets a working BitBake environment, for the `bitbake` tool's runner
(`src/bitbake/env.rs`).

### bitbake-setup builds

Checked 2026-11-17 in BitBake's `bin/bitbake-setup` on branches `2.18` and `master`
(`_make_init_build_env`) and `doc/bitbake-user-manual/bitbake-user-manual-environment-setup.rst`
(master); confirmed on bitbake-setup 2.19.0 in the live environment. Each setup's build directory gets
`init-build-env`:

```
# init-build-env wrapper created by bitbake-setup
cd <directory holding oe-init-build-env>
set <build directory>
. ./oe-init-build-env
set --
```

(plus an `export BB_ENV_PASSTHROUGH_ADDITIONS=...` block when the configuration has
`bb-env-passthrough-additions`). It is sourced with no arguments and leaves the shell in the
build directory with `BUILDDIR`, `BBPATH`, `BB_ENV_PASSTHROUGH_ADDITIONS`, `OE_ADDED_PATHS`,
`PYTHONPATH` set and `PATH` extended. Bash keeps positional parameters that a sourced file
changes even when `source` was given arguments (checked with bash 5.3: after
`source s.sh x` where `s.sh` runs `set --`, `$#` is 0), so a wrapper of the form
`source "$1" "$2" && shift 2 && exec "$@"` loses the program with this script (live
verification). The `bitbake-setup` mode (a script named `init-build-env`, found in the
build directory or configured as `init_script`) saves the argv in an array before
sourcing, and so does the `init-script` wrapper
(`__sous_chef_argv=("$@"); source "$1" "$2" && exec "${__sous_chef_argv[@]:2}"`), so an
`init_script` under another name that ends with, or sources a script ending with, `set --`
works too (`tests/bitbake_env.rs`, `runs_through_a_script_that_ends_with_set_dashdash`). The setup directory is
`bitbake-builds/<config>-<machine>`; `conf/` holds `bblayers.conf` with absolute
paths, a `local.conf` with only a comment, `site.conf` as a symlink, and fragments in
`conf/toolcfg.conf`.

### The Wrynose build environment

**Settled** (2026-11-17, live environment, bitbake-setup 2.19.0, kas 5.5,
BitBake 2.18.0, bash 5.3): a `bitbake-setup` build has `<setup dir>/build/init-build-env`,
a script to source that takes no arguments: `cd <openembedded-core>; set <build dir>; .
./oe-init-build-env; set --` (`tests/fixtures/outputs/live/bitbake-setup-build/init-build-env`).
So `oe-init-build-env <build dir>` still works for such a build, and it also works for a kas
build directory (the live verification ran `bitbake-getvar` and `bitbake-layers` through it there, without
touching `conf/`). The final `set --` empties the caller's positional parameters when the
script is sourced from a function or `bash -c` that relies on `$@`. kas builds are entered
with `kas shell` (see live-environment.md); inside it `BUILDDIR` and `BBPATH` are set and
`bitbake` is on `PATH`. Earlier notes: the 6.0 migration guide only says
VSCode setup was dropped from `oe-init-build-env` ("Users are advised to use bitbake-setup
instead") and that the `meta-poky/conf/templates/default` templates moved to OE-core's
`meta` layer. The 6.0 release notes mention `bitbake-setup init` (it writes
`build/conf/auto.conf`) and that devtool ide-sdk looks for "bitbake-setup's init-build-env
first, and oe-init-build-env if not found". So a `bitbake-setup` build directory appears to
have its own `init-build-env` script (confirmed above).

## kas

Checked 2026-11-17 against kas **5.5** (`kas/__version__.py` on `master` that day): the
documentation pages https://kas.readthedocs.io/en/latest/userguide/project-configuration.html,
https://kas.readthedocs.io/en/latest/userguide/env-vars.html,
https://kas.readthedocs.io/en/latest/userguide/kas-container.html and the command pages
(`kas shell`, `build`, `checkout`, `dump`, `lock`), read from their sources in the kas
repository (`docs/userguide/*.rst`, `environment-variables.inc`, `docs/_man/*`), and where
the documentation is silent the code of the same revision: `kas/includehandler.py`,
`kas/config.py`, `kas/repos.py`, `kas/libcmds.py`, `kas/libkas.py`, `kas/context.py`,
`kas/plugins/shell.py`, `kas/plugins/build.py`, `kas/schema-kas.json` and the
`kas-container` script. Observed on a real kas 5.5 checkout of yocto-kiss (`wrynose`): the generated files, `CACHEDIR.TAG`, the lock
file name, the layer order. `src/workspace/kas.rs` implements what follows.

**Files and merging.**

- Formats: YAML (`.yml`, `.yaml`) and JSON (`.json`), chosen by extension; one document
  (`yaml.safe_load`, PyYAML, YAML 1.1). Every file needs `header.version`.
- `a.yml:b.yml` on the command line is the same as a file including both, in order. The
  files must all be in one repository or all outside version control.
- Merge order of one file (`IncludeHandler._internal_include_handler`): its lock file
  `<stem>.lock<.ext>` next to it, if present; then each entry of `header.includes`, depth
  first, in order; then the file itself. All collected configs are merged left to right
  (`_internal_dict_merge`): mappings recursively, keys keep their first position and new
  keys go last; any other value is replaced. So later files win, and the including file
  wins over its includes. `header.version` becomes the highest one.
- A string include is relative to the repository root of the including file; if that file
  does not exist kas falls back to the including file's directory (with a warning). A
  `{repo, file}` include is relative to that repository and is only followed once the
  repository is known (kas iterates checkout and parsing until every repository is
  resolved). Both must resolve inside the repository (`sanitize_include_path`), else kas
  fails. sous-chef never checks out, so a `{repo, file}` include of a repository not on disk
  is listed as a problem, and anything outside is reported and not read.
- The repository root ("top repo path") is `git rev-parse --show-toplevel
  --show-superproject-working-tree` (the superproject of a submodule), else `hg root`, else
  the first file's directory. sous-chef finds it without running git: the nearest ancestor
  with a `.git` directory, `.hg`, or a `.git` file whose `gitdir` is not under `modules/`
  (a worktree); a submodule's `.git` file continues to the superproject.
- `.config.yaml` in `KAS_WORK_DIR` is read when no file is given; only `kas menu` writes it
  (kas writes none on checkout, shell or build: observed).
- Lock files: `kas lock` / `kas dump --lock` write `<stem>.lock.yaml` next to the kas file
  (observed: `kas/kiss.lock.yaml`); it pins with `overrides.repos.<id>.commit`.

**Repositories and layers** (`Repo.factory`, `_create_layers_from_dict`, schema).

- `repos.<id>`: null or a mapping with `name` (default the id), `url`, `type`, `commit`,
  `branch`, `tag`, `refspec` (deprecated, exclusive with the other three), `path`,
  `layers`, `patches`, `signed`, `allowed_signers`. `defaults.repos.{branch,tag,refspec}`
  apply when the repo does not set the key (a key set to null removes the default).
  `overrides.repos.<id>.{commit,branch,url}` replace those of repositories that exist.
- Path: no `url` and no `path`: the top repo path (the project itself; kas performs no
  version control operation). `url` without `path`: `<kas work dir>/<name>`. A relative
  `path` is under the kas work dir. kas therefore clones next to the kas files'
  repository root when kas is started there (observed: `yocto-kiss/openembedded-core`).
- `layers` (kas 5.5 `repos.py` `Repo.factory`: `repo_config.get('layers', {'': None})`,
  then `_create_layers_from_dict`, read 2026-11-18): missing means the repository itself;
  an empty mapping `{}` adds **no** layer (the schema's description says "missing or
  `None` or an empty dictionary" is the repository itself; the code adds one layer per
  entry, so none); null fails kas's schema check (`layers` has `"type": "object"`; every
  file is validated on load, `includehandler.py` `ConfigFile.load`), so kas stops, and
  sous-chef lists it as a problem and adds no layer. `.` is the repository itself; a value
  null or `{prio: n}` adds the layer (`prio` default 0), `disabled` removes it, and so do
  the deprecated values kas compares by Python equality with `['excluded', 'n', 'no',
  '0', 'false', 0]`: those strings, and any plain scalar YAML 1.1 reads as false or as an
  integer 0 (below).
- `BBLAYERS` order: `prio` descending, then repository name, then layer name (`RepoLayer.
  __lt__`); observed on yocto-kiss (`meta-arm/meta-arm` before
  `meta-arm/meta-arm-toolchain`, though `kiss.yaml` lists them the other way round).
- `machine`, `distro`, `target`, `task` default to `qemux86-64`, `nodistro`,
  `core-image-minimal` and `build` (`schema-kas.json`). The environment variables override
  the files (kas 5.5 `config.py`, read 2026-11-18 in the installed package):
  `get_machine` / `get_distro` return `os.environ.get('KAS_MACHINE' / 'KAS_DISTRO', <file
  value or default>)`, so a set variable wins even when empty; `get_bitbake_task` returns a
  command-line `-c` first, else `os.environ.get('KAS_TASK', ...)` the same way;
  `get_bitbake_targets` returns a command-line `--target` first, else the
  whitespace-separated words of `KAS_TARGET` when there is at least one, else the files'
  `target` (a string or a list). Where they act: `MACHINE` and `DISTRO` only in the
  `local.conf` that `write_bbconfig` writes (`MACHINE ??= "<m>"`, `DISTRO ??= "<d>"`); the
  targets also in `BBMULTICONFIG` there (the `mc:` / `multiconfig:` ones); task and targets
  in `kas build`'s command (`bitbake -c <task> <targets>`) and in `kas shell`'s log line.
  So once `local.conf` exists, an override acts only through a kas command that rewrites
  it (not `kas shell -k`, which sous-chef runs). `kas-container` forwards each of the four
  into the container when it is set and not empty. sous-chef reads them from the
  environment it was started in (`KasEnv::from_process`, `KasOverrides`, not tied to a
  directory): `KasProject::machine_or_default`, `distro_or_default`, `targets_or_default`
  and `task_or_default` follow them, and `status` shows a `kas_env` row per override.

**Generated files** (`WriteBBConfig`; observed). Both are rewritten by `kas checkout`,
`kas shell` and `kas build` (unless `-k` / `--keep-config-unchanged`) and carry no
"generated" header:

- `bblayers.conf`: every `bblayers_conf_header` entry as `# <id>` then its text, in id order
  (sorted keys), then `BBLAYERS ?= " \` with one `${TOPDIR}/<relative path> \` line per
  layer, the closing `"`, `BBPATH ?= "${TOPDIR}"`, `BBFILES ??= ""`.
- `local.conf`: every `local_conf_header` entry the same way, then `MACHINE ??= "<m>"`,
  `DISTRO ??= "<d>"`, `BBMULTICONFIG ?= "<mc names of mc: targets>"`, and for
  `isar-rootless` `ISAR_ROOTLESS ?= "1"`.
- The build directory gets `CACHEDIR.TAG`, whose last line is `# kas build directory`
  (observed; the other lines are the cache-directory-tag signature and comments).
- **Before the first checkout** (no build directory, so no `local.conf`) the evaluator
  stands in for the `MACHINE ??=` and `DISTRO ??=` lines (kas 5.5 `libcmds.py`
  `WriteBBConfig._write_local_conf`: the `local_conf_header` entries, then `MACHINE ??=
  "{get_machine()}"`, `DISTRO ??= "{get_distro()}"`, `BBMULTICONFIG ?= "..."`): where
  `conf/bitbake.conf` includes `conf/local.conf` (OE-core Wrynose `bitbake.conf:817`
  `include conf/local.conf`; kas's build directory is first on `BBPATH`, so the generated
  file is the one found), the replay gives `MACHINE` and `DISTRO` the weak defaults
  `KasProject::machine_or_default` / `distro_or_default` (no history entry: there is no
  file), with `??=` semantics: an earlier `??=` loses to them, a later one beats them, any
  other assignment wins, and nothing parsed before the include sees them. When the final
  value is that default, the evaluation says so (`ReplayNotes::target_notes`: `MACHINE =
  "board1" from the kas file kas/board.yaml:5 ...`). When `conf/bitbake.conf` is not found
  at all (before the checkout OE-core is not there) they are applied where it would have
  been parsed; a `bitbake.conf` that never includes `conf/local.conf` gets nothing (BitBake
  would not read kas's file). Not stood in for: the `local_conf_header` entries and
  `BBMULTICONFIG ?=`. With a build directory nothing is added: kas wrote `local.conf`.

**Directories and environment** (environment-variables page; `context.py`).

- `KAS_WORK_DIR` (default: the current directory) and `KAS_BUILD_DIR` (default
  `${KAS_WORK_DIR}/build`) are read by kas and **not exported** into the build environment
  (observed: no `KAS_*` variable inside `kas shell`). Inside `kas shell` kas sets
  `BUILDDIR` and `BBPATH` (the build directory), a minimal `PATH`, `PYTHONPATH`,
  `OE_ADDED_PATHS`, `BB_ENV_PASSTHROUGH_ADDITIONS`, and `HOME` to a temporary directory
  (observed). So sous-chef can only use `KAS_*` from the environment it was started in, and
  only when that names a directory containing, or inside, its working directory, the
  configured build directory or a configured kas file.
- Read in kas 5.5 `context.py` (`Context.__init__`): `work_dir =
  os.environ.get('KAS_WORK_DIR', os.getcwd())`, `build_dir =
  os.environ.get('KAS_BUILD_DIR', os.path.join(work_dir, 'build'))`, both made absolute.
  So the work directory is wherever the user runs kas, which sous-chef cannot know. What it
  can see is what kas left: a build directory with kas's `CACHEDIR.TAG` (`# kas build
  directory`) is `<work dir>/build` unless `KAS_BUILD_DIR` was used, so sous-chef takes
  `KAS_WORK_DIR`, else the parent of such a build directory (the configured one,
  `KAS_BUILD_DIR`, `build/` next to sous-chef.toml or in its working directory), else
  the directory of sous-chef.toml (marked as a guess), else its working directory (a
  guess). With a guessed work directory, where the remote repositories are cloned is a
  guess too, and `org/generated-conf-edit` does not judge `BBLAYERS` entries (w12).
- kas refuses to start when `NETRC_FILE` names a file that does not exist (observed).

**Running a command** (`plugins/shell.py`). `kas shell <files> -c <cmd>` runs
`[$SHELL, "-c", cmd]` with kas's environment in the build directory, where `$SHELL` is the
caller's (observed: `/usr/bin/zsh -c 'bitbake -p'`), so the command string is shell text
for whatever shell the user has. `-k` / `--keep-config-unchanged` skips the steps
`setup_dir`, `finish_setup_repos`, `repos_checkout`, `repos_apply_patches` and
`write_bbconfig`, so nothing is checked out and the configuration files are not rewritten;
the environment is still set up. sous-chef's kas mode always passes it. What `-k` does
**not** skip (kas 5.5 `libkas.py` `setup_parser_keep_config_unchanged_arg`, `libcmds.py`
`Macro`, read 2026-11-18): `setup_home`, `init_setup_repos` and `repo_setup_loop`, then
`setup_environ`. `init_setup_repos` asks the include handler for the repositories that
`{repo, file}` includes name and that it was not given a path for, which on this first
call (`find_missing_repos()` with no paths) is every one of them; `repo_setup_loop` then
fetches them (`repos_fetch`: clone when the directory is missing, `git remote set-url
origin <url>`, a fetch when the wanted commit, tag or branch is not there) and checks
them out (`repo.checkout()`, unless the checkout is dirty), until the includes resolve.
So even `kas shell -k` changes repositories that `{repo, file}` includes name; sous-chef
does not use kas mode for such a project (`KasProject::repo_includes`, `BbEnv::probe`).
`setup_environ` looks for `oe-init-build-env` in every repository's path and stops with
"Did not find any init-build-env script" when none is there; otherwise it sources it with
the build directory, which creates the directory and, when missing, OE-core's template
`conf/local.conf` and `conf/bblayers.conf` (not kas's). So before the first checkout
(OE-core not cloned) `kas shell -k` fails; with the repositories present but no build
directory it runs with OE-core's templates. sous-chef offers kas mode only once the kas
build directory exists.

**Subcommands** (`kas --help`, `kas-container` usage). `build` checks out and runs BitBake
(`-c` there is the task, `--target` the target); `checkout` only checks out and writes the
configuration; `dump` checks out and prints the flat configuration; `lock` writes lock
files; `shell` runs a shell or `-c` command; `for-all-repos`, `clean`, `cleansstate`,
`cleanall`, `purge`, `diff`, `menu`. Global options before the subcommand: kas `-l` /
`--log-level <level>`, `--no-color`, `--version`; `kas-container` adds its own (those with a
value: `--runtime-args`, `--docker-args`, `--ssh-dir`, `--aws-dir`, `--git-credential-store`,
`--git-credential-socket`, `-l` / `--log-level`) and takes the same subcommands.

**YAML 1.1** (kas loads with `yaml.safe_load`, PyYAML 6.0.3 as installed with kas 5.5;
`resolver.py`, `constructor.py`, read 2026-11-18). sous-chef parses with a YAML 1.2
parser (`yaml-rust2`) and reproduces what matters for kas files:

- A plain scalar is a boolean for `yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|
  on|On|ON|off|Off|OFF` and an integer for `0b...`, `0...` (octal), decimal, `0x...` and
  base-60 `1:20` forms (`_` allowed). sous-chef keeps scalars as text and records whether
  one was plain; the one place the type changes kas's result is a layer's value, where a
  plain false or 0 disables the layer (`False == 0` in Python, `0` is a disabled token)
  and a quoted `'No'` is a string kas's schema refuses (`yaml11_false_or_zero`). `y` and
  `n` are strings in PyYAML (its resolver leaves them out).
- Merge keys `<<: *anchor` and `<<: [*a, *b]` (`flatten_mapping`): the merged entries
  come before the mapping's own, its own keys win, and of a list the first mapping wins.
  sous-chef flattens them the same way (`flatten_merge_keys`).
- Nulls (`~`, `null`, `Null`, `NULL`, empty) are the same in both.

**`kas-container`** (the 5.5 script, read 2026-11-18). It runs kas in a container with
the repository of the first kas file (`git rev-parse --show-toplevel`, else `hg root`,
else its directory; `_source_dir_host` from `.config.yaml` when set) mounted at `/repo`
(read-only for rootless docker), `KAS_WORK_DIR` at `/work` (`KAS_WORK_DIR=/work`), and
`KAS_BUILD_DIR`, `DL_DIR`, `SSTATE_DIR`, `KAS_REPO_REF_DIR`, `BB_HASHSERVE_DB_DIR` and
`KAS_BUILDTOOLS_DIR` as `/work/<relative>` when under the work directory, else mounted at
`/build`, `/downloads`, `/sstate`, `/repo-ref`, `/bb-hashserve-db`, `/buildtools`. The kas
file arguments under the repository are rewritten to `/repo/...` (`sed`); for `diff` with
two files the second repository goes to `/repo2`. A shared git worktree gets its common
directory at `/repo-common` and a rewritten `.git` file. `KAS_DISTRO`, `KAS_MACHINE`,
`KAS_TARGET`, `KAS_TASK` (and a few others) are passed in when set and not empty. kas then
writes `bblayers.conf` with `${TOPDIR}/<path relative to the build directory>` computed
inside the container, so a layer of the project repository (`/repo/...`) appears as
`${TOPDIR}/../../repo/...` from `/work/build`; on the host that names a directory that does
not exist unless the work directory's parent happens to hold the repository as `repo/`.
sous-chef reads `bblayers.conf` as it is, so discovery stops on such an entry (`BBLAYERS
in ... lists ..., which is not a directory`), with a hint that kas-container may have
written the file when the kas project generates that build directory. Not reproduced:
mapping container paths back to the host.

Not reproduced: `env`, `patches`, `signers`, `buildtools`, `artifacts`,
`menu_configuration`; JSON comments.

## Releases

Decided 2026-11-17. Wrynose (6.0 LTS) is the primary target, Scarthgap (5.0 LTS) is
fully supported, Kirkstone (4.0 LTS) is the floor; `src/release.rs` holds the table below as
`Feature::first()` / `Feature::last()`. A row marked *verify* has `Feature::verified()` false
and must not be used to report an error. No row is marked *verify* at present.

| `Feature` | Behaviour | First | Last | Source checked |
|---|---|---|---|---|
| `SplitClassDirs` | `inherit` searches `classes-<type>/` along `BBPATH` before `classes/` | 4.1 langdale (BitBake 2.2) | (current) | Yocto migration guide 4.1, "Classes now split by usage context"; BitBake `lib/bb/parse/parse_py/BBHandler.py` `inherit` on branches `2.0` and `2.2` |
| `InheritDefer` | the `inherit_defer` directive | 5.0 scarthgap (BitBake 2.8) | (current) | BitBake release branches, recorded under "Directives" |
| `IncludeAll` | the `include_all` directive | 5.2 walnascar (BitBake 2.12) | (current) | BitBake release branches, recorded under "Directives" |
| `UnpackDir` | `do_unpack` unpacks into `UNPACKDIR` (`${WORKDIR}/sources-unpack`), not `WORKDIR` | 5.1 styhead | (current) | Yocto migration guide 5.1 |
| `WorkdirAsSourceDir` | `S = "${WORKDIR}"` is accepted | 4.0 kirkstone (floor) | 5.0 scarthgap | Yocto migration guide 5.1 ("If a recipe has S set to be WORKDIR, this is no longer supported, and an error will be issued.") |
| `AddFragments` | the `addfragments` directive (three-argument form) | 5.2 walnascar (BitBake 2.12) | (current) | BitBake `ConfHandler.py` `__addfragments_regexp__` and `ast.py` `AddFragmentsNode`: absent on branch `2.10` and tag `yocto-5.1.4`, present on branch `2.12` (`ac0973009`) and tag `yocto-5.2.4`; added by `f68774670` (see "Configuration fragments") |
| `BuiltinFragments` | `addfragments` takes a fourth argument, the built-in fragments variable (`machine/x` sets `MACHINE`); the three-argument form is an unparsed line | 5.3 whinlatter (BitBake 2.16) | (current) | `3b9d7bea9` "parse/ast: add support for 'built-in' fragments", first in tag `yocto-5.3`; the four-group regex on branches `2.16` (`713fbbdb9`) and `2.18`, the three-group one on `2.12` and `yocto-5.2.4` |
| `RecipeVirtualProviders` | `DEPENDS` words in `BB_RECIPE_VIRTUAL_PROVIDERS` are replaced with `PREFERRED_PROVIDER_<word>` at finalisation | 5.2 walnascar (BitBake 2.12) | (current) | `ast.py` `handleVirtRecipeProviders`: absent on branch `2.10`, present on `2.12`, `2.16`, `2.18`; added by `fb119c788` "parse/ast: Add support for BB_RECIPE_VIRTUAL_PROVIDERS" (2025-01-21, in tag `2.12.0`) (see "Replay") |
| `AddPyLib` | the `addpylib` directive (base configuration only) | 4.2 mickledore (BitBake 2.4) | (current) | BitBake `ConfHandler.py` `feeder`: absent on branches `2.0` and `2.2`, present on `2.4` and `2.18`; added by `afb8478d3` (`2.3.1~96`) (see "Directives") |
| `ClassExtendDeferred` | a `BBCLASSEXTEND` variant's class is deferred (`extendfunc` calls `BBHandler.inherit_defer`), so it is parsed after the recipe's own deferred inherits; before, it is inherited at once | 5.3 whinlatter (BitBake 2.16) | (current) | `ast.py` `multi_finalize` `extendfunc`: `inherit` on branches `2.0`, `2.6`, `2.10`, `2.12`; `inherit_defer` on `2.16`, `2.18` (`8e741b2e8`, in `2.15.0`); the head of `2.8` defers too (`139f61fe9`, Scarthgap point releases from `yocto-5.0.11`), which the release alone cannot tell apart: on Scarthgap `release::class_extend_order` reads the workspace's BitBake (see "Class-extended variants") |
| `DeferredInheritsClassOverride` | OE-core's `base_eventhandler` sets `CLASSOVERRIDE = "class-<c>"` on `RecipePreDeferredInherits` when `native`, `nativesdk`, `crosssdk` or `cross` is a deferred inherit | 5.3 whinlatter | (current) | OE-core `d58f94d568` "base: Add deferred class event handler" (branches `whinlatter`, `wrynose`, not `walnascar` or `scarthgap`); BitBake `205d461c0` "event: Add event for deferred inherits" (branches `2.16`, `2.18`) |
| `PrInWorkdir` | `WORKDIR` ends in `${EXTENDPE}${PV}-${PR}` (later: `${PV}`) | 4.0 kirkstone (floor) | 4.2 mickledore | OE-core `meta/conf/bitbake.conf` on branches `kirkstone`, `langdale`, `mickledore` (`.../${PN}/${EXTENDPE}${PV}-${PR}`) and `nanbield`, `scarthgap` (`.../${PN}/${PV}`); Yocto migration guide 4.3, "Versioning changes" ("PE and PR are no longer included in the work directory path") |
| `KeptUntilKirkstone` | what the 4.1 guide removes is still there: `PEP517_BUILD_API` | 4.0 kirkstone (floor) | 4.0 kirkstone | migration guide 4.1, "Miscellaneous changes"; `git grep -w PEP517_BUILD_API` in OE-core `meta/`: 5 hits on `kirkstone`, none on `langdale` |
| `KeptUntilLangdale` | what the 4.2 guide removes is still there: `SERIAL_CONSOLE`, `PACKAGEBUILDPKGD`, classes `rust-bin`, `package_tar`, the `OEBasic` signature handler; BitBake keeps `LAYERSERIES_COMPAT_<c>` and `LAYERSERIES_CORENAMES` while later `layer.conf` files are read | 4.0 kirkstone (floor) | 4.1 langdale | guide 4.2, "Removed variables", "Removed classes", "LAYERSERIES_COMPAT for custom layers"; OE-core: the variables have hits on `langdale`, none on `mickledore`; `classes-recipe/rust-bin.bbclass` and `classes-global/package_tar.bbclass` on `langdale`, absent on `mickledore`; `meta/lib/oe/sstatesig.py` `SignatureGeneratorOEBasic` (`name = "OEBasic"`) on `langdale`, absent on `mickledore`; BitBake `cookerdata.py` `delVar("LAYERSERIES_COMPAT_%s")` / `delVar("LAYERSERIES_CORENAMES")` absent on branches `2.0`, `2.2`, present on `2.4` (`6709aedcc`) |
| `KeptUntilMickledore` | what the 4.3 guide removes is still there: `PERLARCH`, `PERLVERSION` (`perl-version.bbclass`), `QEMU_USE_SLIRP` (`testimage.bbclass`), `SERIAL_CONSOLES_CHECK`, class `glide`; and (x7) `SRCPV` carries the source revision, so a `_git` recipe needs `${SRCPV}` in `PV` | 4.0 kirkstone (floor) | 4.2 mickledore | guide 4.3, "Removed variables", "Removed classes", "Versioning changes" ("The SRCPV variable is no longer needed in PV ... you can remove it (leaving behind the "+")"); OE-core hits on `mickledore`, none on `nanbield`; `classes-recipe/glide.bbclass` on `mickledore`, absent on `nanbield`; `bitbake.conf` `SRCPV = ""` and `package.bbclass` appending the revision to `PKGV` when `PKGV` has a `+`: OE-core `a8e7b0f932` "base/package: Move source revision information from PV to PKGV", contained in `nanbield` and later, not `mickledore` |
| `KeptUntilNanbield` | what the 5.0 guide removes is still there: `DEPLOY_DIR_TAR`, `oldincludedir` (`bitbake.conf` exports it on `nanbield`; `scarthgap`'s `autotools.bbclass` passes `--oldincludedir=${includedir}`) | 4.0 kirkstone (floor) | 4.3 nanbield | guide 5.0, "Removed variables"; OE-core `meta/conf/bitbake.conf` on `nanbield` and `scarthgap` |
| `KeptUntilScarthgap` | what the 5.1 guide removes is still there: `TCLIBCAPPEND`, `VOLATILE_LOG_DIR`, `VOLATILE_TMP_DIR` (in `BB_RENAMED_VARIABLES` from `styhead`), class `siteconfig`, QA check `license-incompatible` (renamed `license-exception`); `obsolete-license` is in `WARN_QA` (in `ERROR_QA` from `styhead`) | 4.0 kirkstone (floor) | 5.0 scarthgap | guide 5.1, "Removed variables", "Removed classes", "Miscellaneous changes"; OE-core `bitbake.conf` `BB_RENAMED_VARIABLES` (27 entries on `scarthgap`, 30 on `styhead`), `classes/siteconfig.bbclass` (on `scarthgap`, absent on `styhead`), `classes-global/insane.bbclass` `WARN_QA` / `ERROR_QA` on both |
| `KeptUntilStyhead` | what the 5.2 guide removes is still there: `BB_DANGLINGAPPENDS_WARNONLY` (renamed from `walnascar`), `PACKAGE_SNAP_LIB_SYMLINKS`, `ACLOCALDIR`, `ACLOCALEXTRAPATH`, class `migrate_localcount`, image feature `debug-tweaks`, toolchain providers `virtual/${TARGET_PREFIX}gcc` and friends; a git URL without `branch=` is a warning and `branch=a,b` is split | 4.0 kirkstone (floor) | 5.1 styhead | guide 5.2, "Removed variables", "Removed classes", "debug-tweaks removed", "Virtual toolchain provider changes", "Git fetcher" sections; OE-core: `BB_RENAMED_VARIABLES[BB_DANGLINGAPPENDS_WARNONLY]` first on `walnascar`, `classes/migrate_localcount.bbclass` absent there, `ACLOCALDIR` / `ACLOCALEXTRAPATH` set in `autotools.bbclass` on `styhead`, absent from `meta/` on `walnascar`, `image.bbclass` `IMAGE_FEATURES[validitems]` has `debug-tweaks` on `styhead`, not on `walnascar` (an invalid feature is `SkipRecipe`), `gcc-cross.inc` / `binutils-cross.inc` / `gcc-runtime.inc` `PROVIDES` `virtual/${TARGET_PREFIX}...` on `styhead`, `virtual/cross-*` / `virtual/${MLPREFIX}compilerlibs` on `walnascar`; BitBake `fetch2/git.py`: `bb.warn("... does not set any branch parameter ...")` on `2.10`, `ParameterError("The url does not set any branch parameter or set nobranch=1.")` on `2.12` (`2515fbd10`) |
| `KeptUntilWalnascar` | what the 5.3 guide removes is still there: `GPE_MIRROR`, `BUILDHISTORY_RESET`, classes `kernel-fitimage`, `icecc`; `S` may contain `${WORKDIR}` and `S = "${UNPACKDIR}/git"` is accepted | 4.0 kirkstone (floor) | 5.2 walnascar | guide 5.3, "Removed variables", "Removed classes", "S = ${WORKDIR}/something no longer supported", "S = ${WORKDIR}/git ... should be removed"; OE-core: the variables and `classes-recipe/kernel-fitimage.bbclass`, `classes/icecc.bbclass` on `walnascar`, absent on `whinlatter`; `insane.bbclass` `do_qa_unpack` `bb.fatal('S should be set relative to UNPACKDIR ...')` and the `/git` check from `46480a5e66` (on `whinlatter`, `wrynose`) |
| `KeptUntilWhinlatter` | what the 6.0 guide removes is still there: `DISTRO_FEATURES_DEFAULT`, `DISTRO_FEATURES_BACKFILL`, `DISTRO_FEATURES_BACKFILL_CONSIDERED`, `MACHINE_FEATURES_DEFAULT`, `MACHINE_FEATURES_BACKFILL`, `MACHINE_FEATURES_BACKFILL_CONSIDERED` (renamed from `wrynose`), `CVE_CHECK_SHOW_WARNINGS`, classes `create-spdx-2.2`, `cve-check`, `oelint`; the `bzr`, `osc`, `cvs` fetchers, and the `npm` / `npmsw` fetchers enabled | 4.0 kirkstone (floor) | 5.3 whinlatter | guide 6.0, "Changes in how default DISTRO_FEATURES and MACHINE_FEATURES are provided", "cve-check class removed", "Support for SPDX 2.2 removed", "Removed classes", "BitBake fetcher removals"; OE-core `bitbake.conf` `BB_RENAMED_VARIABLES` on `wrynose` (lines 124-129; not on `whinlatter`), the classes in `meta/classes/` on `whinlatter`, absent on `wrynose`; BitBake `fetch2/__init__.py` imports `bzr`, `osc`, `cvs` on `2.16`, not on `2.18`; `npm.py` / `npmsw.py` `raise SkipRecipe("The npm fetcher has been disabled ...")` on `2.18`, not on `2.16` |
| `CveStatus` | OE-core's CVE check reads `CVE_STATUS[<id>]`, `CVE_CHECK_STATUSMAP`, `CVE_STATUS_GROUPS` (before: `CVE_CHECK_IGNORE` only) | 4.3 nanbield | (current) | OE-core `meta/lib/oe/cve_check.py`: `def decode_cve_status` on `nanbield`, `scarthgap`, `styhead`, `walnascar`, `whinlatter`, `wrynose`, absent on `kirkstone`, `langdale`, `mickledore` (`34f682a24b` "cve-check: add option to add additional patched CVEs", contained in `nanbield` and later) |
| `CveStatusCpe` | a `CVE_STATUS` value may be `detail: cpe:vendor:product:description`, and the status counts only for a matching `CVE_PRODUCT` | 5.1 styhead | (current) | `decode_cve_status` compares `status_split[1].strip() == "cpe"` on `styhead` and later, not on `scarthgap` (`abca80a716` "cve-check: encode affected product/vendor in CVE_STATUS", contained in `styhead` and later) |
| `CvePatchContentLines` | patch contents are read line by line (every id on a line starting with `CVE:`; a file-name id needs four or more digits after the year); before, `CVE:( CVE-\d{4}-\d+)+` anywhere | 5.2 walnascar | (current) | `def parse_cves_from_patch_contents` on `walnascar`, `whinlatter`, `wrynose`, not on `styhead` (`87c6da6816` "cve-check: Rework patch parsing", contained in `walnascar` and later) |
| `FileLayerName` | BitBake sets `FILE_LAYERNAME` for a recipe before parsing it | 4.3 nanbield (BitBake 2.6) | (current) | BitBake `cookerdata.py` `_parse_recipe`: `bb_data.setVar("FILE_LAYERNAME", layername)` on branch `2.8`, absent on `2.0`; added by `7090a14b0` (contained in branches `2.6` and later, not `2.4`); `bitbake -e` on Kirkstone prints no `FILE_LAYERNAME` (acc-releases) |
| `FeaturesBackfill` | OE-core's `base.bbclass` anonymous python calls `oe.utils.features_backfill` for `DISTRO_FEATURES` and `MACHINE_FEATURES`: every word of `<VAR>_BACKFILL` in neither `<VAR>` nor `<VAR>_BACKFILL_CONSIDERED` is appended (`d.appendVar`, i.e. `<VAR>:append`) | 4.0 kirkstone (floor) | 5.3 whinlatter | `base.bbclass` anonymous python on `kirkstone` (`classes/`), `scarthgap` and `whinlatter` (`classes-global/`), not on `wrynose`, which has `<VAR>_DEFAULTS` and `oe.utils.filter_default_features` in `bitbake.conf` (OE-core `159148f4de`, `3194d6868d`); `lib/oe/utils.py` `features_backfill` the same on kirkstone and scarthgap; `bitbake -e packagegroup-core-boot` on both: `append utils.py:133 [features_backfill] " rtc qemu-usermode"` (acc-releases) |
| `DefaultMcNamedDefault` | The default configuration is named `default`: `parseConfigurationFiles(prefiles, postfiles, mc = "default")` sets `BB_CURRENT_MC = "default"`, so OE-core's `require conf/multiconfig/${BB_CURRENT_MC}.conf` reads its empty `meta/conf/multiconfig/default.conf`; later `BB_CURRENT_MC = ""` | 4.0 kirkstone (floor) | 5.1 styhead (BitBake 2.10) | BitBake `cookerdata.py` `parseConfigurationFiles(..., mc = "default")` on `kirkstone` (2.0) and `scarthgap` (2.8), `mc = ""` on Wrynose's 2.18; dropped by `0fa0d8d76` ("cooker/cache: Drop mc 'default' string value", first released in 2.12 / Walnascar); OE-core `bitbake.conf:817` (kirkstone) and `:828` (scarthgap) require the file, `:824` on Wrynose has the python form that requires nothing for `""` (acc-unfollowed) |
| `AssignmentWhitespaceWarning` | BitBake warns about an assignment without whitespace on both sides of the operator ("has a lack of whitespace around the assignment") | 5.3 whinlatter (BitBake 2.16) | (current) | guide 5.3, "Space around equal assignment"; BitBake `24772dd2a` "parse/ConfHandler: Add warning for deprecated whitespace usage" in `ConfHandler.feeder` (the `whitespace` / `whitespace2` groups of `__config_regexp__`), on branch `2.16`, not `2.12` |

Renames older than the floor (no `Feature`: every supported release rejects them):
BitBake's `bitbake_renamed_vars` (`lib/bb/data_smart.py`, the same 9 names on branches `2.0`
and `2.18`) and OE-core's `BB_RENAMED_VARIABLES` on the `kirkstone` branch (27 flags, still
present on `wrynose`). Setting one, a flag included, makes `DataSmart.setVar` /
`setVarFlag` print "Variable X has been renamed to Y" and mark the parse failed
(`_FAILPARSINGERRORHANDLED`; `ast.finalize` raises). The obsolete license names are OE-core's
`obsolete_license_list()` (`meta/lib/oe/license.py`), identical on `kirkstone` and
`wrynose`; the `obsolete-license` QA check is in `WARN_QA` up to `scarthgap` and in
`ERROR_QA` from `styhead`.

Details:

- **Class directories.** BitBake 2.0 (`kirkstone`) `inherit`: a name that is not absolute and
  does not end in `.bbclass` becomes `classes/<name>.bbclass`, searched with
  `bb.utils.which(BBPATH, ...)`; nothing refers to `classes-recipe` or `classes-global`.
  BitBake 2.2 (`langdale`) loops over `["classes-" + __bbclasstype, "classes"]`, each along
  the whole `BBPATH`, first match wins. The 4.1 migration guide adds that a class used in the
  wrong context is an error during parsing, and that `classes/` keeps working in every
  context. `workspace::resolve` (`find_class`, `class_candidates`) follows `ws.release`.
- **Release removals.** Every migration-guide change and where lint covers it (or why it
  does not) is the "Release removals" table of lint-rules.md; `hygiene/release-removed`
  holds the rows, each tied to one of the `KeptUntil*` features above.
- **`UNPACKDIR`.** The 5.1 guide: "Files from do_unpack now unpack to WORKDIR/sources-unpack/
  rather than WORKDIR/", and recipes that reference `SRC_URI` files through `WORKDIR`
  "likely need changing to UNPACKDIR".

## Scaffold conventions

What the generators (`src/scaffold/`) rely on, beyond the rules above.

### Scaffold: sources, `S` and build-system classes

Checked 2026-11-17 against the Yocto migration guides for 5.1 and 5.3, OE-core
`meta/conf/bitbake.conf` on the branches `kirkstone`, `styhead`, `walnascar`, `whinlatter`,
`wrynose` and `master`, `meta/classes-global/base.bbclass` (`styhead`), `go.bbclass`
(`kirkstone`, `wrynose`), and BitBake `lib/bb/fetch2/__init__.py` and `git.py` (branch `2.0`).
`src/scaffold/recipe.rs` follows this.

| Release | default `S` | `UNPACKDIR` | git unpack directory (no `destsuffix`) |
|---|---|---|---|
| kirkstone .. scarthgap | `${WORKDIR}/${BP}` | absent | `git/` under `WORKDIR` |
| styhead, walnascar | `${WORKDIR}/${BP}` | `??= "${WORKDIR}/sources-unpack"` | `git/` under `UNPACKDIR` |
| whinlatter, wrynose, master | `${UNPACKDIR}/${BP}` | `??= "${WORKDIR}/sources"` | `${BB_GIT_DEFAULT_DESTSUFFIX}` = `${BP}` |

- **Styhead move.** `base_do_unpack` (styhead): when `S` is under `WORKDIR` but not under
  `UNPACKDIR`, the first path component of `S` below `WORKDIR` is removed from `WORKDIR`
  before unpacking and, if it exists under `UNPACKDIR` afterwards, moved to `WORKDIR`. So
  `S = "${WORKDIR}/git"` and the default `${WORKDIR}/${BP}` keep working on styhead and
  walnascar (5.1 guide: "`S = "${WORKDIR}/${BP}"`, `S = "${WORKDIR}/git"` and also deeper
  paths continue to work as expected without changes").
- **5.1:** `S = "${WORKDIR}"` is an error; a recipe with only `file://` sources should set
  `S = "${UNPACKDIR}"` (the guide's recommended pattern). Go recipes add
  `destsuffix=${GO_SRCURI_DESTSUFFIX}` to `SRC_URI`.
- **5.3:** "If a recipe has S set to be `${WORKDIR}/something`, this is no longer supported,
  and an error will be issued"; the git fetcher unpacks into `BB_GIT_DEFAULT_DESTSUFFIX`
  (= `${BP}`), matching the default `S`, so `S = "${WORKDIR}/git"` should be removed.
- **Fetcher parameters** (BitBake 2.0, unchanged in meaning later): `subdir=<rel>` unpacks a
  URL into `<unpack root>/<rel>` (any fetcher); git's `destsuffix` defaults to `git/` and
  the checkout goes to `<unpack root>/<destsuffix>`.
- **Go:** `go.bbclass` on kirkstone has no `GO_SRCURI_DESTSUFFIX`; its `go_do_unpack` sets a
  missing `destsuffix` to `<basename of S>/src/${GO_IMPORT}/`. On wrynose
  `GO_SRCURI_DESTSUFFIX = "${@os.path.join(os.path.basename(d.getVar('S')), 'src', d.getVar('GO_IMPORT')) + '/'}"`
  and `GO_IMPORT` must be set. No single `SRC_URI` serves both, so a go recipe follows the
  workspace release when the layer claims releases on both sides of Styhead.

Consequences used by the generator:

- **git:** `destsuffix=${BP}` with no `S` line works on every supported release (kirkstone:
  `${WORKDIR}/${BP}` = `S`; styhead/walnascar: unpacked to `${UNPACKDIR}/${BP}`, then moved to
  `${WORKDIR}/${BP}` = `S`; whinlatter on: `${UNPACKDIR}/${BP}` = `S`). `sous-chef` has no
  `Feature` for the 5.3 git change, so it always writes this form.
- **local `file://` only:** `S = "${UNPACKDIR}"` when every release the layer is checked
  against has `UnpackDir`; `S = "${WORKDIR}"` when every one has `WorkdirAsSourceDir`;
  otherwise `subdir=${BP}` on each entry and the default `S` (the same reasoning as for git).
- **tarball:** the default `S` (`${BP}` under the unpack root) on every release, when the
  tarball's top directory is `<pn>-<pv>`.

Build-system classes, by file listing of OE-core `meta/classes` (`kirkstone`) and
`meta/classes-recipe` (`scarthgap`, `wrynose`): `autotools`, `cmake`, `meson`, `cargo`,
`go`, `module` (external kernel modules), `setuptools3`, `python_setuptools_build_meta`,
`python_flit_core`, `python_poetry_core` exist on all three; `python_hatchling` exists on
scarthgap and wrynose, not on kirkstone; `cargo-update-recipe-crates` is not on kirkstone. No
class used by the generator was renamed between kirkstone and wrynose (`distutils3` became
`setuptools3` before kirkstone). OE-core's `meta-skeleton` `hello-mod_0.1.bb` (wrynose) uses
`inherit module` and `RPROVIDES:${PN} += "kernel-module-hello"`.

A git URL without `branch` (and without `nobranch=1`): BitBake 2.0 `fetch2/git.py`
`urldata_init` warns ("does not set any branch parameter. The future default branch used by
tools and repositories is uncertain") and falls back to `master`. The generator asks for a
branch instead of relying on that.

### Scaffold: layers and classes

Checked 2026-11-17 against OE-core `wrynose` (`meta/lib/bblayers/create.py`,
`meta/lib/bblayers/templates/layer.conf`, `meta/classes-global/base.bbclass`) and BitBake
`master` (`lib/bb/parse/ast.py`). `src/scaffold/layer.rs` and `class.rs` follow this.

- **`bitbake-layers create-layer`:** the layer name is the basename of the directory and is
  also the collection (`--layerid` overrides it); default priority 6; `LAYERSERIES_COMPAT`
  is filled from `LAYERSERIES_CORENAMES`; the `layer.conf` template extends `BBPATH` with
  `${LAYERDIR}`, adds `recipes-*/*/*.bb` and `.bbappend` to `BBFILES`, sets
  `BBFILE_COLLECTIONS`, `BBFILE_PATTERN_<id> = "^${LAYERDIR}/"`, `BBFILE_PRIORITY_<id>`,
  `LAYERDEPENDS_<id> = "core"` and `LAYERSERIES_COMPAT_<id>`; it writes `README` and
  `COPYING.MIT` and an example recipe. The generator differs where M6 says so: compat from
  the core layer's own `LAYERSERIES_COMPAT` (equal to `LAYERSERIES_CORENAMES` in OE-core),
  `README.md`, `COPYING.MIT` and `recipes-example/` only when asked. It adds the new path inside
  the last plain `BBLAYERS` assignment of `bblayers.conf` (as `${TOPDIR}/../<dir>` when the
  layer is beside the build directory's parent), falling back to an appended
  `BBLAYERS += "<path>"`; how `bitbake-layers add-layer` edits the file was not checked.
- **Tasks a class may override without `addtask`:** `base.bbclass` has `addtask fetch`,
  `unpack after do_fetch`, `configure after do_patch`, `compile after do_configure`,
  `install after do_compile`, `build after do_populate_sysroot` (and others), and
  `EXPORT_FUNCTIONS do_fetch do_unpack do_configure do_compile do_install`; `do_patch` comes
  from `meta/classes-global/patch.bbclass` (`addtask patch after do_unpack`,
  `EXPORT_FUNCTIONS do_patch`, implemented by python `patch_do_patch`). Any other task a class defines needs `addtask`.
- **`EXPORT_FUNCTIONS`** (`ExportFuncsNode`): in class `c`, `do_x` becomes a stub calling
  `c_do_x` (the function is named `<classname>_<func>`); a class name containing `-` with a
  shell function is fatal ("contains a dash character and is calling an sh function"), so
  the generator refuses `-` in the name of a class with tasks.

### Scaffold: `.inc` split

What `src/scaffold/inc_split.rs` relies on, all from rules already recorded above:

- `require <pn>.inc` with a relative name is tried in the including file's directory
  first ("Finding files"), so an `.inc` beside the `.bb` files is the one found.
- While the `.inc` is parsed, `FILE` is the `.inc` and is restored afterwards ("Replay",
  `FILE`): an immediate expansion (`:=`, `${...}` in `inherit` / `include`, also inside a
  class inherited from the `.inc`, since classes do not reset `FILE`) of `PN` gives
  `defaultpkgname`, of `PV` `1.0`. `THISDIR` / `FILE_DIRNAME` are the same directory. Lazy
  values are expanded after the whole recipe and its bbappends, with `FILE` the recipe
  again, so moving a lazy statement into the `.inc` does not change it.
- Operators read the current value of exactly the name written ("Datastore"); `:append`
  and friends are applied at the end ("Overrides", parse time); `unset` clears flags.
  The generator treats any two statements on the same variable name (any override form)
  as order-dependent, and a flag (`VAR[f]`) as separate from the value.
- Checked in BitBake 2.18.0 (live environment): a plain assignment `VAR = "x"` during
  parsing leaves the flags of `VAR` alone. `ast.py` `DataNode.eval` calls
  `setVar(key, val, parsing=True)` for an assignment without a flag; `data_smart.py`
  `setVar` (lines 544-626) then only registers override variants for a name with `:` and
  writes `self.dict[var]["_content"]`, while flags live in `self.dict[var][<flag>]`, written
  by `setVarFlag` (line 762). So `SRC_URI = ...` and `SRC_URI[sha256sum] = ...` may change
  order. The before/after evaluation test (`tests/scaffold_inc_split.rs`) checks this case
  against the sous-chef evaluator, which models flags the same way.
- `addtask` / `deltask` change only the task list (`__BBTASKS`, kept by the replay since
  w8); their relative order is kept by the generator (all of them count as touching the
  task list).
- (w8) The plan evaluates every version before and after the split, the planned files held
  in memory (`eval::evaluate_with_overlay`; the configuration cache and the index are not
  changed), and is refused when any final value, flag, function piece text, anonymous python
  text or `addtask` / `deltask` / `addhandler` statement order differs; the notes name the
  variables. The static order and `FILE` analysis above runs first: the cases it finds that
  involve python (an immediate expansion that reaches `${@...}`, which the evaluator leaves
  unexpanded both times) or a file it cannot read refuse the split on their own; the others
  are only explanations, and a split they would have refused is made when the evaluation
  shows no change (`:append` reordered past a version's own `=`: `:append` is applied at
  the end of parsing, "Overrides").
- (w9) The split never changes which recipes and bbappends BitBake collects: it modifies
  existing `.bb` files under their own names and creates one `.inc`, and `collect_bbfiles`
  keeps only names ending in `.bb` / `.bbappend` (BitBake 2.18.0 `lib/bb/cooker.py` lines
  1936-1946), bbappends being matched to recipes by file name ("Finding files"). So the
  evaluation with an overlay, which replaces file contents but takes bbappends and the
  collection from the index, sees the bbappends BitBake would apply.

## OE-core checks and defaults used by lint

Checked against OE-core master (2026-11) unless marked:

- **`pkgvarcheck`** (`meta/classes-global/insane.bbclass`, anonymous python): only when
  `PACKAGES` is not empty, for each listed variable (`RDEPENDS`, `RRECOMMENDS`,
  `RSUGGESTS`, `RCONFLICTS`, `RPROVIDES`, `RREPLACES`, `FILES`, `pkg_preinst`,
  `pkg_postinst`, `pkg_prerm`, `pkg_postrm`, `ALLOW_EMPTY`), `if d.getVar(var, False):`
  reports it as set without a package. `override/missing-package` follows it. Confirmed
  on OE-core Wrynose `33a6bd6c` (`insane.bbclass:1586-1591`): `getVar(var, False)`
  is the unexpanded final value, so an empty one (`bitbake.conf:336 FILES = ""`) is never
  reported, and `+=` of an empty value (which stores a space) is. `image.bbclass:31` sets
  `PACKAGES = ""`, so its own `RDEPENDS +=` / `RRECOMMENDS +=` (lines 34-35) are never
  checked.
- **`populate_lic_qa_checksum`** (`insane.bbclass`): `if lic == "CLOSED": return`, then
  `if not lic_files and d.getVar('SRC_URI')` is an error. So `LIC_FILES_CHKSUM` is required
  only when `LICENSE` is not `CLOSED` and `SRC_URI` is not empty (`hygiene/missing-metadata`).
- **`meta/conf/bitbake.conf` defaults** that lint must not count as set:
  `SUMMARY ?= "${PN} version ${PV}-${PR}"`, `LICENSE ??= "INVALID"`, `HOMEPAGE = ""`,
  `SRCREV ??= "INVALID"`. The `UNPACKDIR` defaults per release are in the table under
  "Scaffold: sources, `S` and build-system classes" (none on kirkstone and scarthgap).

Relied on by lint; settled against BitBake 2.18.0 and OE-core Wrynose (`33a6bd6c`)
in the live environment:

- OE-core has an `uppercase-pn` QA check reporting upper-case letters in `PN`
  (`org/recipe-path`): confirmed, `insane.bbclass:1557` ("PN: %s is upper case, this can
  result in unexpected behavior."), listed in `CHECKLAYER_REQUIRED_TESTS`.
- `IMAGE_INSTALL` is read only by image recipes (`org/policy-in-recipe`): confirmed by
  grep: as that exact name it is read only by `classes-recipe/image.bbclass` and
  `core-image.bbclass` (and recorded by `classes/buildhistory.bbclass`). A machine conf may
  still add to it (`meta-kiss-ti`'s `dogbonedark.conf` has `IMAGE_INSTALL:append`).
- The fetcher's checksum lookup (`fetch2/__init__.py` `FetchData.configure_checksum`):
  confirmed with refinements. For an entry with `name=<n>` the expected value is the URL
  parameter `<n>.sha256sum=`, else the URL parameter `sha256sum=`, else the flag
  `SRC_URI[<n>.sha256sum]`; without `name`, the parameter `sha256sum=`, else
  `SRC_URI[sha256sum]`. So with `name=<n>` the flag `SRC_URI[sha256sum]` is **not** used.
  Checksums are looked up only for `http`, `https`, `ftp`, `ftps`, `sftp`, `s3`, `az`,
  `crate`, `gs`, `gomod` and `npm` URLs (other types get none).
- The `SRCREV` lookup (`srcrev_internal_helper`): confirmed and extended. For `name=<n>`
  the variables tried are `SRCREV_<n>:pn-<pn>`, `SRCREV_<n>`, `SRCREV:pn-<pn>`, `SRCREV`
  (without a name only the last two), first value set and not `INVALID`; a `rev=` URL
  parameter is used when none is set, and must equal the variable's value otherwise
  ("Conflicting revisions").

## What the static evaluator cannot do

- `${@python expression}` in values, apart from the pure helpers of "Inline python
  evaluated statically" and class functions within "Class functions interpreted", reading
  certain values
- anonymous python functions and event handlers (since `acc-overflag` a write whose
  condition is false on static values is known not to happen: "Anonymous python writes
  that cannot happen")
- `d.setVar` / `d.appendVar` inside classes (e.g. `PACKAGECONFIG` processing in `base.bbclass`)
- side effects of inline python (`${@d.setVar(...)}`; BitBake runs a `:=` value's python
  at once, even when a later `=` replaces it)
- `inherit` / `require` whose argument depends on any of the above
- **class-extended variants** (`BBCLASSEXTEND`): evaluated since w10 (see "Class-extended
  variants" under "Parse order"). What stays out: the filters and package-variable renames
  of the class-extension handlers and of `nativesdk.bbclass`'s anonymous python (flagged;
  the `PROVIDES` filters are computed on static values since w11 / w12);
  a variant whose `BBCLASSEXTEND` word only python or a global `BBCLASSEXTEND:append`
  (multilib configuration) adds is not found **by name** (the tools' name test reads the
  static words of the recipe's files first), though the pointer
  `virtual:<word>:<layer>:<path>` evaluates it when the finalised value lists it; words
  other than `native`, `nativesdk` and `multilib:<variant>` are not resolved by name.
- **`BBMASK`** (BitBake 2.18.0 `lib/bb/cooker.py` `CookerCollectFiles.collect_bbfiles`:
  `BBMASK.split()`, a leading `|` dropped from a word, each word compiled alone and ignored
  when invalid, the rest joined with `|` and `re.search`ed in the path of each file the
  `BBFILES` globs gave): applied (w6) when the configuration's value (default machine and
  distro) is static; masked files are `files.not_collected = 'bbmask'` (no recipe, no
  provider, no bbappend edge, not linted). Recomputed after every full refresh that
  changed a file, and (w10) after a one-file refresh of any file the configuration pass
  behind the marks read (a `.conf`, an `.inc` a conf includes, a global class; the index
  records that list), of a new file, or of a removed one. The paths searched
  are the workspace's canonical ones, not the `BBLAYERS` spelling (the `LAYERDIR` gap). A
  value with python or undefined variables, or a word Rust's `regex` cannot compile, is not
  applied and every evaluation says so (`note: BBMASK is set but sous-chef does not apply
  it`). (w8) An evaluation for an explicit `machine` or `distro` compares its own static
  `BBMASK` with the index's marks: the files the index collects plus those it marked
  `bbmask` are searched with the evaluation's mask, and when the masked set differs the
  evaluation gets `note: BBMASK for this machine and distro differs from the one the index
  applied (...): it would also mask N files: ...; it would not mask N files the index
  treats as masked: ...` (`replay::bbmask_note`); recipe names, providers and bbappends
  still follow the index's mask. A `BBMASK` written with an override variant
  (`BBMASK:boardx`) is often not static in the configuration pass, because `OVERRIDES`
  holds `pn-${PN}` and `layer-${FILE_LAYERNAME}` there; it then gets the "does not apply"
  note instead.
- **Skipped recipes** (OE-core `classes-global/base.bbclass`, Wrynose, anonymous python):
  `SKIP_RECIPE[<PN>]` non-empty; `COMPATIBLE_MACHINE` set (and `PARSE_ALL_RECIPES` not
  true) that `re.match`es (anchored at the start only) no entry of
  `MACHINEOVERRIDES.split(":")`; `COMPATIBLE_HOST` set (and neither `SOURCE_MIRROR_FETCH`
  nor `PARSE_ALL_RECIPES` true) that does not `re.match` `HOST_SYS`. Nothing is hidden: when
  every value involved is static (no python, no undefined variable, not set by anonymous
  python by name) and the check fails, the evaluation gets `note: BitBake would skip this
  recipe: ...` (`replay::skip_reasons`), shown by `recipe`, `var`, `deps`, `overrides`.
  (w8) When the check fails on what is known but unknown values could still decide it, the
  note is `note: BitBake may skip this recipe: ...` naming them: `COMPATIBLE_MACHINE` that
  matches none of the known entries of `MACHINEOVERRIDES` while some entries hold python or
  undefined variables ("N parts of MACHINEOVERRIDES are not evaluated") or anonymous python
  sets it by name; a `COMPATIBLE_MACHINE` / `COMPATIBLE_HOST` / `HOST_SYS` that is not
  static, unset `HOST_SYS`, a regular expression Rust cannot compile. A match on a known
  `MACHINEOVERRIDES` entry is a match (nothing said). On yocto-kiss `MACHINEOVERRIDES` is
  `${@...}...${@...}dogbonedark` (the `soc-family.inc` and `arch-arm*.inc` `=.` python
  glued to the machine name, no `:` outside the python), so no entry was known statically
  until x1; with those helpers evaluated it is `armv7a:ti-soc:ti33x:dogbonedark`, as
  BitBake's.
  `SKIP_RECIPE` is said only when its flag is static. (w10) The two matches are public as
  `eval::compatible_machine(need, entries)` and `eval::compatible_host(need, host_sys)` so
  they can be run with given values (`tests/skip_live.rs` runs them with BitBake's).
  (w11) Two more skips, in the same three-way notes (`eval::skips`, `Replay::features_check_notes`,
  `Replay::virtual_provider_notes`):
  - **`features_check.bbclass`** (OE-core Wrynose `33a6bd6cc8`
    `classes-recipe/features_check.bbclass`, anonymous python; Whinlatter the same;
    `origin/scarthgap` has no `TUNE` kind, tests `PARSE_ALL_RECIPES` as a plain string, not
    `bb.utils.to_boolean`, and words the `DISTRO` message like the others): unless
    `PARSE_ALL_RECIPES` is true, for each kind of `DISTRO`, `MACHINE`, `COMBINED`, `IMAGE`,
    `TUNE` in that order, with `features = set(<kind>_FEATURES.split())`: a non-empty
    `ANY_OF_<kind>_FEATURES` disjoint from it skips ("one of '<any>' needs to be in
    <kind>_FEATURES"), then the words of `REQUIRED_<kind>_FEATURES` missing from it ("using
    DISTRO '<DISTRO>', which is missing required DISTRO_FEATURES: '<missing>'"; for the other
    kinds "missing required <kind> feature[s] '<missing>' (not in <kind>_FEATURES)"), then
    the words of `CONFLICT_<kind>_FEATURES` in it ("conflicting <kind> feature[s] '<x>' (in
    <kind>_FEATURES)"); the first raise ends it. A kind with none of the three set is passed
    over (only the "doesn't use it" warning depends on that). sous-chef runs it when the
    recipe inherits the class, reading the kinds list (`for kind in [...]`), the
    `PARSE_ALL_RECIPES` test and the `DISTRO` wording from the workspace's own class: "would
    skip" when a check fails on known words (a required word missing from a value known
    completely, a conflicting word among the known words, an `ANY_OF` list disjoint from a
    value known completely; when an earlier check of the class's order is undecided, the
    note adds that BitBake may give that reason instead), "may skip" naming the list that is
    not known (python, undefined variables, a value anonymous python or a handler changes),
    nothing when every check passes on known words. Message word order: Python joins a
    `set`; here the words are sorted. (w12) "Known words" are taken as present only when
    they are certain (`skips::Words::certain`, from `DataStore::history`): every word of a
    value that is not flagged; for a flagged value, a word some operation contributed that
    is `Applied` with no uncertain override decision on it (no override condition, or
    every element of it written in `OVERRIDES`, or `OVERRIDES` itself certain), taken from
    the operation's expanded text when that is certain and else from its literal words, and
    that no `:remove` whose condition is not certain can take out. No word is certain when
    an override variant of the value that is inactive may be active (it would replace the
    whole value), when a `:remove` with python or undefined variables may apply, or when a
    statement the replay could not apply, or a file reached through an uncertain
    reference, may set it. A check whose outcome depends on a word that is only possibly
    present (in the features or in the `REQUIRED_` / `CONFLICT_` / `ANY_OF_` lists) gives
    "may skip" naming it ("'x11' only possibly in DISTRO_FEATURES (an override decision on
    it depends on OVERRIDES, which is not known statically)"), never "would skip" and never
    silence. A value flagged only because it holds inline python keeps its literal words as
    certain, as before. The `RecipeParsed` check below decides on the certain `virtual/`
    words of `PROVIDES` and `BB_MULTI_PROVIDER_ALLOWED` the same way.
  - **`base_eventhandler` on `RecipeParsed`** (OE-core Wrynose `classes-global/base.bbclass`;
    Kirkstone and Scarthgap the same code with `SOURCE_MIRROR_FETCH` tested as a plain
    string): unless `SOURCE_MIRROR_FETCH` is true, for each word `p` of the recipe's final
    `PROVIDES` that starts with `virtual/` and is not in `BB_MULTI_PROVIDER_ALLOWED`,
    `PREFERRED_PROVIDER_<p>` **as the recipe's own datastore expands it** that is non-empty
    and not the recipe's `PN` skips it ("PREFERRED_PROVIDER_<p> set to <x>, not <pn>"). It
    reads neither `PREFERRED_PROVIDERS` nor other recipes: it is not provider selection,
    so sous-chef decides it from the evaluated recipe, not from `eval::providers`. Run when
    the workspace's `base_eventhandler` handles `RecipeParsed` with that code (`"PREFERRED_PROVIDER_"
    + p` in its body). "Would skip" on static values; "may skip" when the preference, `PN`
    or `BB_MULTI_PROVIDER_ALLOWED` is not known, or when `PROVIDES` is not known and its
    python part (or, for a value python changes, its known words) mentions `virtual/`; a
    `PROVIDES` word python makes from text without `virtual/` is not considered.

  On yocto-kiss (w11, `tests/skip_live.rs`): the static notes say "would skip" for 13
  recipes (barebox, u-boot, edk2-firmware for `virtual/bootloader`; musl, musl-locales,
  newlib, picolibc, mesa-gl, linux-dummy, linux-yocto-dev, linux-yocto-rt, linux-yocto-tiny
  for their virtual providers; systemd for `CONFLICT_DISTRO_FEATURES = "sysvinit"`), none of
  them one BitBake parsed; most `features_check` notes are "may skip" because the static
  `DISTRO_FEATURES` there holds python. (w12) With the certain-words rule the counts there
  are unchanged (13 "would skip", 274 "may skip"): the words those notes decide on come from
  operations applied with no uncertain override decision, and no uncertain `:remove` or
  override variant of the `*_FEATURES` values applies. (x1) With the pure python helpers
  evaluated (`MACHINEOVERRIDES`, `DISTRO_FEATURES`, `COMPATIBLE_HOST` and the rest known):
  259 "would skip" and 6 "may skip" (3 `COMPATIBLE_HOST` lookaheads Rust's `regex` cannot
  compile, 1 `COMPATIBLE_HOST` that is not static, waffle's `REQUIRED_DISTRO_FEATURES` that
  is not static, and mesa-tools-native, whose `DISTRO_FEATURES` `native_virtclass_handler`
  filters); every "would skip" is among the
  260 recipes the same checks skip with BitBake's own values, and none names a recipe
  BitBake parsed.
- **`INCOMPATIBLE_LICENSE`** (OE-core Wrynose `33a6bd6c`, `classes-global/base.bbclass`
  anonymous python lines 591-621, only when neither `SOURCE_MIRROR_FETCH` nor
  `PARSE_ALL_RECIPES` is true; `lib/oe/license.py` `skip_incompatible_package_licenses`,
  `incompatible_license`, `incompatible_pkg_license`, `flattened_licenses` /
  `FlattenVisitor` / `LicenseVisitor.get_elements`, `expand_wildcard_licenses`,
  `apply_pkg_license_exception`, `canonical_license`, `license_ok`): `bad =
  (INCOMPATIBLE_LICENSE or "").split()`; `pkgs = PACKAGES.split()`; when `pkgs` is empty
  nothing is skipped. `skip_incompatible_package_licenses` returns nothing (so nothing is
  skipped) when `bad` is empty or `PN` starts with `nativesdk-` or `gcc-source-` or ends
  with `-native`, `-cross-${TARGET_ARCH}`, `-cross-initial-${TARGET_ARCH}`,
  `-crosssdk-${SDK_SYS}`, `-crosssdk-initial-${SDK_SYS}`,
  `-cross-canadian-${TRANSLATED_TARGET_ARCH}`; otherwise `bad` goes through
  `expand_wildcard_licenses` (`AGPL-3.0*`, `GPL-3.0*`, `LGPL-3.0*` become their `-only` and
  `-or-later` names; any name in `obsolete_license_list()` or any other `*` is `bb.fatal`,
  for every recipe), an obsolete license in `INCOMPATIBLE_LICENSE_EXCEPTIONS` (the part
  after `:`) is `bb.fatal`, and for each package the patterns left after removing
  exceptions written `<pkg>:<lic>` are checked against `LICENSE:<pkg>`, or `LICENSE` when
  that is empty: the license string is split on `&|() `, names are `[a-zA-Z0-9.+_\-]+`
  (two in a row get `&`; anything else is `InvalidLicense`, `bb.fatal`), parsed as a Python
  expression (`&` binds tighter than `|`), and flattened keeping, at each `|`, the left
  side if every license in it, mapped through `SPDXLICENSEMAP[lic]`, matches no pattern
  (`fnmatchcase`), else the right side; the package is skipped when a kept license matches
  a pattern. The recipe is skipped only when **every** package is, with `SkipRecipe("it
  has incompatible license(s): <sorted unique list>")`, the list being the recipe
  `LICENSE`'s own incompatible licenses (against `bad` **unexpanded**, no exceptions) plus
  every package's. sous-chef (w8, `replay::license_skip`, `eval/license.rs`) does this on
  static values: "would skip" with BitBake's list when everything is known, nothing when
  some package keeps a compatible license, "may skip" naming what is not known (a
  `LICENSE` with python, undefined variables, or a form it does not parse such as `A (B)`,
  `PACKAGES`, a non-static `SPDXLICENSEMAP` flag, `INCOMPATIBLE_LICENSE` itself), and
  `note: BitBake would stop parsing this recipe: ...` for the fatal cases. On yocto-kiss
  `INCOMPATIBLE_LICENSE` is not set.

These are reported, never silently guessed. Authoritative mode (M5) covers them.

## Not yet verified

Statements above that rest on documentation, memory or the source alone, not on a check
against BitBake's behaviour or output:

- Multiconfig (x5, "Multiconfig"): checked on Scarthgap only (real-checks, one
  multiconfig `musl` with `TCLIBC` and `TMPDIR`; see that section). Still from the source
  alone: Kirkstone and Wrynose (the Wrynose python `require`, `BB_CURRENT_MC = ""`), two
  or more multiconfigs, a multiconfig that sets `MACHINE` (so another machine conf), which
  `?=` wins between `local.conf`, the multiconfig file and the machine conf, `bitbake -e
  mc:<name>` (configuration only), and BitBake's errors for an unknown name and for a
  listed name without a file.
- kas: `layers` null and `{}`, the `KAS_*` overrides, what `kas shell -k` does (before the
  first checkout and with `{repo, file}` includes), the YAML 1.1 rules and `kas-container`
  were settled from the kas 5.5 and PyYAML 6.0.3 source (see "kas"), not by running kas
  (the live environment ran only `kas checkout`, `kas dump` and `kas shell -c`); the kas
  keys sous-chef does not read (`env`, `patches`, ...) were not looked at.
- The skip and license notes ("Skipped recipes", `INCOMPATIBLE_LICENSE`, the `BBMASK`
  difference note): from the BitBake and OE-core source and fixture tests. (w11) On
  yocto-kiss 13 "would skip" notes fire (the virtual-provider and `features_check` checks),
  none for a recipe BitBake parsed and none for one `show-appends` lists as not skipped;
  the machine and host checks there still give "may skip" only (`MACHINEOVERRIDES` holds
  python), and `INCOMPATIBLE_LICENSE` is unset. (w10) The machine and host checks themselves were compared with BitBake by
  running them with the `MACHINEOVERRIDES` / `HOST_SYS` from the `bitbake -e` dumps
  (differential.md, "Workspace-level comparisons", skip checks): 83 recipes judged skipped,
  none of them one BitBake parsed, 16 of 24 `show-appends` verdicts the same and the other
  8 skipped by BitBake for values or checks outside them. (w11) With the `features_check`
  and virtual-provider checks added: 21 of 24 the same; the 3 left have a
  `COMPATIBLE_MACHINE` that is not static. Not compared: the license check, and the
  reason BitBake gives (the comparison sees only skipped or not, so a "would skip" note
  naming a later check than the one BitBake raises first is not caught).
- The variant class order on Scarthgap ("Class-extended variants") and the `native`
  `PROVIDES` filter: from the BitBake / OE-core source and fixture tests; the filter's
  result matched `bitbake -e gmp-native` (`PROVIDES`, differential.md "After w11-final");
  no Scarthgap workspace was run. (w12) The `nativesdk` and multilib `PROVIDES` filters:
  from the OE-core source (`lib/oe/classextend.py`, `nativesdk.bbclass`,
  `multilib.bbclass`) and fixture tests; the `nativesdk` result matched `bitbake -e
  nativesdk-zlib` (differential.md "After w12-final"); the multilib one was not compared
  (the live workspace has no multilib configuration).
- The class type of an `inherit` in an `.inc` that a `.conf` or a global class reaches
  ("Which handler parses an included file"): from the source and tests; no such `inherit`
  exists on yocto-kiss (every `inherit` in an `.inc` there is reached from recipes only).
- `bitbake -e`: the `# expansion of NAME threw ...` line is from `emit_var`, not seen in
  real output.
- Task logs: the make and quilt messages are those tools' own formats, not checked
  against a source (autoconf's `configure: error:`, wget's and, since y3-leftovers, gcc's
  were seen in real logs: `<file>:<line>:<col>: error: <message>` after `<file>: In
  function '<name>':`, then the source line as `<line> | <text>` and a caret line, and
  make's `make[2]: *** [Makefile:<n>: <target>] Error 1` lines); build.py's `Backtrace
  (metadata-relative locations):` was not seen in a real log (the real failures had the
  run-file backtrace only).
- Running BitBake: the second client's failure after about 20 s of waiting (from
  `lib/bb/main.py`, not observed); the server's behaviour on cancel with
  `BB_SERVER_TIMEOUT` set (not tried); a kas-mode cancel with a `$SHELL` that does not
  `exec` the last command of `-c` (live it was bash, which did; the fake kas of the tests
  waits as a parent).
- How `bitbake-layers add-layer` edits `bblayers.conf` (not run).
- The release that first has `python_hatchling` (present on Scarthgap and Wrynose, absent on
  Kirkstone; Langdale to Nanbield not checked).
- File-name order: for a longer invalid UTF-8 sequence, that Rust's and Python's decoders
  find the same invalid bytes (both follow the Unicode "maximal subpart" rule; not
  separately checked).

## Images

What the `image` tool relies on (OE-core Wrynose `1dc4b90`).

- **What is asked for.** `classes-recipe/image.bbclass`: `PACKAGE_INSTALL ?= "${IMAGE_INSTALL}
  ${ROOTFS_BOOTSTRAP_INSTALL} ${FEATURE_INSTALL}"`; `FEATURE_INSTALL` is the words of
  `FEATURE_PACKAGES_<f>` for each word `f` of `IMAGE_FEATURES` without the `[optional]` flag
  (`lib/oe/packagegroup.py` `required_packages`); those with it go to `FEATURE_INSTALL_OPTIONAL`
  and so to `PACKAGE_INSTALL_ATTEMPTONLY`. `LINGUAS_INSTALL` is installed too (the class adds it
  to the image's `RDEPENDS`). `IMAGE_FEATURES` gets `EXTRA_IMAGE_FEATURES` in `bitbake.conf`.
- **What was installed.** `classes-recipe/rootfs-postcommands.bbclass` `write_image_manifest`
  writes `format_pkg_list(pkgs, "ver")` (`lib/oe/utils.py`: `<package> <arch> <version>` per
  line, sorted, runtime names) to `IMAGE_MANIFEST`, deployed as
  `${DEPLOY_DIR_IMAGE}/${IMAGE_LINK_NAME}.manifest`.
- **Why.** The package manager resolves `RDEPENDS` and `RRECOMMENDS` as `do_package` left them
  (runtime names after `runtime_mapping_rename`, shared-library dependencies added), which is
  what the package data records. Complementary packages (`IMAGE_INSTALL_COMPLEMENTARY`) are
  matched by glob after that and depend on nothing that names them.
- **Features.** The anonymous python of `image.bbclass` takes the words of
  `IMAGE_FEATURES_REPLACES_<f>` out of `IMAGE_FEATURES` for each feature `f`.
- **What is recorded and what is written.** Of 5,038 packages of 97 recipes (the build of
  `core-image-minimal`, qemux86-64), every `RDEPENDS` and `RRECOMMENDS` the evaluated recipes name is in
  the package data. The package data has more: with a version, the packages of shared libraries; without
  one, what classes add (`update-rc.d`, the provider of `update-alternatives`), and for `-dev`, `-dbg` and
  split packages the packages of the same kind. Nothing is added to a package group, which has no files.
- **After installing** (`lib/oe/rootfs.py`, `lib/oe/package_manager`). Complementary packages are asked for
  with their `RDEPENDS` only; a pattern is tried with the package's name, its name in the recipe and
  the recipe's. `run-postinsts` is removed when no script waits for the first boot: `dnf` removes
  what only it needed too, `opkg` and `apt` do not. With `read-only-rootfs` (not with
  `read-only-rootfs-delayed-postinsts`) the packages of `ROOTFS_RO_UNNEEDED` are removed.
- **Over time.** `classes/buildhistory.bbclass` writes, in
  `${BUILDHISTORY_DIR}/images/${MACHINE_ARCH}/${TCLIBC}/${IMAGE_BASENAME}`,
  `installed-package-sizes.txt` (`<n>\tKiB\t<package>`, `PKGSIZE` rounded to KiB by
  `oe-pkgdata-util read-value`) and `image-info.txt` (`IMAGESIZE = <KiB>`, `du -ks` of the root
  file system), and commits them after the build unless `BUILDHISTORY_COMMIT` is not `"1"`.

## Kernel configuration

What the `kconfig` tool relies on (OE-core Wrynose `1dc4b90`, the `kern-tools` it builds).

- **With `kernel-yocto.bbclass`.** `do_kernel_configme` runs `scc --force -o <meta>:cfg,merge,meta
  ${includes} $sccs_defconfig $bsp_definition $sccs $patches $KERNEL_FEATURES_FINAL`, so the merge order
  is: defconfig, BSP definition, `SRC_URI`, `KERNEL_FEATURES`. The tool looks for that text in the
  class the recipe inherits, and warns when it is not there.
  - The defconfig is `arch/${ARCH}/configs/${KBUILD_DEFCONFIG}` of the source when that variable is
    set (one in `SRC_URI` is then dropped), else the `SRC_URI` file with `defconfig` in its path.
  - The BSP definition is the `.scc` file with both a `define ... ${KMACHINE}` and a
    `define ... ${LINUX_KERNEL_TYPE}` line. Of several, `spp` takes the second of the sorted list.
  - The search path is the `type=kmeta` directories, the directories of the `.scc`, `.cfg` and patch
    files of `SRC_URI`, and two directories of the source. `spp` sorts it by length, longest first.
  - An `.scc` file is a shell script, but `spp` puts its `include` lines in place first. `include ...
    nocfg` leaves out the `kconf` lines below it, except `force kconf`. `define` sets the variables
    the `if` lines test (`KARCH`), from there on.
  - Fragments are copied to `configs/<branch>/<path below the search directory>`. Two with the same
    name there are one file, the second; the tool warns.
  - `LINUX_VERSION_EXTENSION` is appended as `CONFIG_LOCALVERSION` after the merge.
- **Without it.** `kernel.bbclass` copies `${UNPACKDIR}/defconfig` and looks at no `.cfg`. `busybox.inc`
  and `u-boot-configure.inc` call `merge_config.sh` with `find_cfgs(d)`: the `.cfg` files of `SRC_URI`, in
  order.
- **What takes effect.** `merge_config.sh` writes the last value of each option and runs `make
  allnoconfig` or `alldefconfig` on it; Kconfig then drops what its dependencies do not allow.

Checked 2026-12-16 against the real tools: for each of the 746 `.scc` files of `yocto-kernel-cache`
(`yocto-6.18`), `scc` and the tool give the same list (8,584 fragments in 742 of them; both refuse the
other 4; `tests/kmeta_live.rs`). Not modelled: `as_module`, `# OVERRIDE:` expressions other than
`$MODULE_OR_Y`; both are warned about.

## Device trees

What the `devicetree` tool relies on (OE-core Wrynose `1dc4b90`, linux-yocto 6.18).

- **Of the kernel.** `kernel-devicetree.bbclass` runs `make <entry>` for each word of
  `KERNEL_DEVICETREE`; an entry with `/dts/` in it is cut to its file name. The kernel builds
  `arch/${ARCH}/boot/dts/<name>.dts` (`.dtso` for a `.dtbo`) with `cpp -nostdinc -undef -D__DTS__ -I
  scripts/dtc/include-prefixes`, then `dtc`. `<name>-dtbs := base.dtb x.dtbo` in the Makefile next to it
  makes `<name>.dtb` with `fdtoverlay`.
- **Of other recipes.** `devicetree.bbclass` compiles `DT_FILES` of `DT_FILES_PATH`, or all `.dts` files and
  overlays there, with the directories of `DT_INCLUDE`. The class puts those in a python `set`, so their
  order is not fixed; the tool takes them as written. `PREFERRED_PROVIDER_virtual/dtb` names the recipe
  whose trees go into a FIT image.
- **Which file.** A `.dts`, `.dtsi`, `.dtso` or `.h` of `SRC_URI` is taken for the file of the same name in the
  source: recipes copy it there with `subdir=` or in a function, which is not followed.
- **Which patch.** The result of each hunk is looked up in the file; the lines it added are the patch's. If
  no hunk is found, the patch is not in that source.
- **Compiling** is done by `timber-core` (https://github.com/yudjinn/timber), which follows `cpp` and `dtc`.
  sous-chef gives it only the files that the build's include directories hold.

Checked 2026-12-16 against the real `cpp` and `dtc` 1.7.2: the same nodes, properties, values and order for
all 3,588 device tree sources and overlays of the kernel (`tests/dts_live.rs`). Of the values shown for
them, the 2,939,864 that can be compiled alone are those in the tree; 1,146,074 have names or references
in them, and 10,369 are written by a macro and shown compiled
(`mcp::tools::devicetree::tests::values_shown_are_those_compiled`).
