# Commands

Every command of `sous-chef`, with examples. `sous-chef <command> --help` lists all options. The
same answers are given to an AI assistant as MCP tools; [mcp-tools.md](mcp-tools.md) describes their
output in full.

The outputs below are real, from a Wrynose build of `qemux86-64` with OE-core, meta-poky and
meta-openembedded, and a small writable layer `meta-demo`. They are shortened: `...` stands for
left-out lines, and some columns and notes are dropped.

| I want to | Command |
|---|---|
| see what a recipe is made of | [`recipe`](#recipe) |
| know a variable's value, and who set it | [`var`](#var) |
| know what a recipe needs, or who needs it | [`deps`](#deps) |
| know why two machines or distros differ | [`compare`](#compare) |
| know which overrides are in effect | [`overrides`](#overrides) |
| find something in the layers | [`search`](#search), [`item`](#item), [`class`](#class), [`layers`](#layers) |
| check my layer, or fix it | [`lint`](#lint), [`audit`](#audit) |
| see what my change does before I build | [`impact`](#impact), [`diff`](#diff) |
| create a recipe, bbappend, layer or class | [`scaffold`](#scaffold) |
| configure the kernel | [`kconfig`](#kconfig) |
| know what is in a device tree, and who set it | [`devicetree`](#devicetree) |
| see what an image will hold before I build it | [`image --show preview`](#image) |
| see what updating a layer does to my image | [`image --update LAYER=REV`](#image) |
| see which licences my image ships | [`image --show licenses`](#image) |
| know whether my image is affected by a CVE | [`image IMAGE CVE-ID`](#image) |
| look into a finished build | [`image`](#image), [`pkgdata`](#pkgdata) |
| know why a build failed, or ran again | [`log`](#log), [`sigs`](#sigs), [`slice`](#slice) |
| see what sous-chef found, or run it as a server | [`status`](#status), [`index`](#index), [`serve`](#serve), [`hook`](#hook) |

## In general

- **Where to run it.** In a build repository or directory. `--build-dir DIR`, `--config FILE` and
  `--layer DIR` work with every command; the settings of `sous-chef.toml` are in the
  [README](../README.md#configuration).
- **Pointers.** `meta:recipes-support/curl/curl_8.19.0.bb:71` is layer, path in the layer, and line.
  `sous-chef item` prints those lines.
- **Output.** A table on a terminal, tab-separated text in a pipe; `| head` and `| less` are fine.
  `--format table|text|json` chooses; `audit`, `diff`, `impact` and `lint` have formats of their own, see each.
- **Recipes** are given by name (`curl`), name and version (`curl_8.19.0`), or pointer. A variant has
  its own name (`curl-native`), a multiconfig its prefix (`mc:NAME:curl`).
- **Uncertain values.** `final (uncertain)` means that the value depends on python sous-chef does not
  run. `var --authoritative` asks BitBake instead.
- **Exit status.** 0 when there is an answer, 2 when there is none (an unknown recipe, a wrong option).
  `lint` also exits with 1 when it finds an error.
- **Completion** of recipes, variables, machines and layers: `source <(COMPLETE=bash sous-chef)`, or
  `zsh`, `fish`, `elvish`, `powershell`.

## Recipes and variables

### `recipe`

A recipe's files, version, classes and main values. `--show` gives another view: `tree` (every file
read), `outline`, `sources`, `tasks`, `packages`, `cve`.

```console
$ sous-chef recipe curl
field    value                                          loc
recipe   curl 8.19.0                                    meta:recipes-support/curl/curl_8.19.0.bb
layer    meta (priority 5)                              -
inherit  autotools                                      meta:recipes-support/curl/curl_8.19.0.bb:68
SUMMARY  Command line tool and library for client-side  meta:recipes-support/curl/curl_8.19.0.bb:1
         URL transfers
...

$ sous-chef recipe curl --show sources
file://CVE-2026-6276.patch
  type: file (patch)   state: active   file: meta:recipes-support/curl/curl/CVE-2026-6276.patch
  status: Upstream-Status: Backport
          [https://github.com/curl/curl/commit/3a19987a87f393d9394fe5acc7643f6c263c92db]
  loc: meta:recipes-support/curl/curl_8.19.0.bb:12-49
...
```

### `var`

The final value of a variable and every statement on the way to it, also those that have no effect.
Without a recipe: in the configuration. `--machine` and `--distro` evaluate for another one, `--flags`
adds `VAR[flag]` statements.

```console
$ sous-chef var PACKAGECONFIG curl
applied
  op: ??=   loc: meta:recipes-support/curl/curl_8.19.0.bb:71
  snippet: PACKAGECONFIG ??= "${COMMON_PACKAGECONFIG} ${@bb.utils.filter('DISTRO_FEATURES', 'ipv6',
           d)} aws libidn"
inactive
  op: =   override: class-native   loc: meta:recipes-support/curl/curl_8.19.0.bb:72
  snippet: PACKAGECONFIG:class-native = "${COMMON_PACKAGECONFIG} ipv6"
...
final: "basic-auth bearer-auth digest-auth ipfs negotiate-auth openssl proxy threaded-resolver
  verbose zlib ipv6 aws libidn"

$ sous-chef var CFLAGS busybox --machine qemuarm64
$ sous-chef var DISTRO_FEATURES
$ sous-chef var SRC_URI curl --authoritative      # runs bitbake -e
```

### `deps`

What a recipe needs, and where that is written. `--kind` is `build` (default), `runtime`,
`packageconfig`, `reverse` (who needs it), `providers` or `mcdepends`; `--depth N` goes further.

```console
$ sous-chef deps curl
autoconf-native
  depth: 1   provider: autoconf-native (the `native` variant of autoconf 2.73)   source: DEPENDS
  loc: meta:classes-recipe/autotools.bbclass:29
...

$ sous-chef deps zlib --kind reverse
openssh 10.3p1
  depth: 1   kind: DEPENDS   target: zlib
  loc: meta:recipes-connectivity/openssh/openssh_10.3p1.bb:11   status: by name
...

$ sous-chef deps virtual/kernel --kind providers
linux-yocto
  version: 6.18 (PREFERRED_VERSION_linux-yocto = "6.18%")
  status: selected by PREFERRED_PROVIDER_virtual/kernel   loc: meta:classes-recipe/kernel.bbclass:18
...
```

### `compare`

What differs between machines (`--machines`), distros (`--distros`) or multiconfigs (`--mcs`). With a
variable: its values and the statements that make the difference. Without: every variable the recipe
sets differently. `-` as the recipe stands for the configuration. A single machine is compared with
the one of `local.conf`.

```console
$ sous-chef compare busybox SRC_URI --machines qemux86-64,qemuarm64
=
  override: append:x86-64   loc: meta:recipes-core/busybox/busybox_1.37.0.bb:72
  snippet: SRC_URI:append:x86-64 = " file://sha_accel.cfg"   qemux86-64: applied
  qemuarm64: inactive
SRC_URI has 2 different values
...

$ sous-chef compare curl --machines qemuarm64
$ sous-chef compare - MACHINE_FEATURES --machines qemuarm64
```

### `overrides`

The entries of `OVERRIDES`, lowest priority first, and where each comes from. `--show conditional`
lists the statements of the recipe that depend on an override, `--show dead` those whose override
matches nothing.

```console
$ sous-chef overrides busybox
priority  entry          from                                  loc
0         linux          OVERRIDES <- TARGET_OS                meta:conf/bitbake.conf:169
2         pn-busybox     OVERRIDES                             meta:conf/bitbake.conf:800
5         qemux86-64     OVERRIDES <- MACHINEOVERRIDES <-      build:conf/local.conf:1
                         MACHINE
...

$ sous-chef overrides busybox --show conditional
inactive
  condition: libc-musl   name: SRC_URI:append:libc-musl
  loc: meta:recipes-core/busybox/busybox_1.37.0.bb:71
  snippet: SRC_URI:append:libc-musl = " file://musl.cfg"
...
```

## Finding things in the layers

### `search`

Statements by name (default), or with `--mode` `text`, `regex` or `fts` (words) by content. `--in-layer`,
`--recipe`, `--kind` and `--file-kind` narrow it, `--limit` sets how many (30).

```console
$ sous-chef search 'PACKAGECONFIG[gnutls]'
meta:recipes-extended/wget/wget_1.25.0.bb:41
  kind: assign   item: [PACKAGECONFIG[gnutls] 41]
  snippet: PACKAGECONFIG[gnutls] = "--with-ssl=gnutls,,gnutls"
...

$ sous-chef search 'systemctl enable' --mode text
$ sous-chef search 'CVE-2026-\d+' --mode regex --recipe curl
```

### `item`

The lines a pointer names, or a statement by name.

```console
$ sous-chef item --name do_install --recipe zlib
meta:recipes-core/zlib/zlib_1.3.2.bb:41-43 sha256=48c2792c29c9
do_install() {
	oe_runmake DESTDIR=${D} install
}

$ sous-chef item meta:recipes-core/zlib/zlib_1.3.2.bb:41-43 --context 3
```

### `class`

Which file a class name leads to, the variables a recipe can set for it, and its tasks. `--show users`
lists who inherits it, `--show outline` its statements.

```console
$ sous-chef class cmake
field             value                                        loc
file              wins (inherit), meta priority 5              meta:classes-recipe/cmake.bbclass
interface         OECMAKE_SOURCEPATH ??= "${S}"                meta:classes-recipe/cmake.bbclass:8
interface         OECMAKE_GENERATOR ?= "Ninja"                 meta:classes-recipe/cmake.bbclass:15
...

$ sous-chef class cmake --show users
```

### `layers`

The layers with priority, releases and dependencies, and those on disk that are not enabled. `--show
appends` says what each bbappend matches, `shadowed` which recipes and classes hide another, `compat`
which layers do not claim the release.

```console
$ sous-chef layers
meta
  priority: 5   collections: core   compat: wrynose   writable: no   bb: 950   bbappend: 0
  inc: 332   bbclass: 234   conf: 79
...

$ sous-chef layers --show appends
bbappend                         priority  matches                         status
meta-demo:recipes-support/curl/  10        meta:recipes-support/curl/      applies
curl_%.bbappend                            curl_8.19.0.bb
...
```

## Changing things

### `lint`

Checks your writable layers and build configuration, or the recipe, file or layer given; `--all` checks
every layer. The rules are in [lint-rules.md](lint-rules.md). `--fix` shows what can be corrected, and
`--fix --write` does it. `--migrate-to RELEASE` reports what a newer release needs. `--format sarif` and
`--format github` are for CI ([ci.md](ci.md)).

```console
$ sous-chef lint
1 finding in 5 files: 1 error, 0 warning, 0 info; by rule: override/legacy-syntax 1
severity	rule	pointer	message
error	override/legacy-syntax	meta-demo:recipes-demo/hello/hello_1.0.bb:5	legacy `_` override syntax in `FILES_${PN}`, which current BitBake rejects or treats as a different variable; write `FILES:${PN}`

$ sous-chef lint --fix
--- meta-demo:recipes-demo/hello/hello_1.0.bb
+++ meta-demo:recipes-demo/hello/hello_1.0.bb
@@ -2,7 +2,7 @@
 LICENSE = "CLOSED"
 SRC_URI = "file://hello.c"
 DEPENDS += "zlib"
-FILES_${PN} += "/opt/hello"
+FILES:${PN} += "/opt/hello"
...

$ sous-chef lint --fix --write
$ sous-chef lint meta-demo --migrate-to wrynose
```

### `impact`

Which final values a change changes, for every recipe it reaches, and whether it would stop the build.
`--base REV` compares your layers with a git revision. `--edit` tries a file you have not put in place.
`--machines` evaluates for more than one machine, and `--format markdown` is for a pull request.

```console
$ sous-chef impact --base HEAD
recipe	variable	change	loc
curl	DEPENDS	adds nghttp2 nosuchlib	meta:recipes-support/curl/curl_8.19.0.bb:1
curl	PACKAGECONFIG	adds nghttp2	meta-demo:recipes-support/curl/curl_%.bbappend:1
curl	PACKAGECONFIG_CONFARGS	adds --with-nghttp2; lacks --without-nghttp2	meta:classes-global/base.bbclass:454-737
...
warning: nothing provides nosuchlib, which curl now needs (DEPENDS at meta-demo:recipes-support/curl/curl_%.bbappend:2): BitBake stops with "Nothing PROVIDES"

$ sous-chef impact --base origin/main --machines qemux86-64,qemuarm64 --format markdown
$ sous-chef impact --edit meta:recipes-core/zlib/zlib_1.3.2.bb=/tmp/zlib_new.bb
```

### `diff`

What changed in a layer's recipes between two revisions of its repository, statement by statement, and
which of your bbappends that touches. Useful before you update an upstream layer. `--all` takes every
recipe instead of those you append or use, `--recipe` one.

```console
$ sous-chef diff meta HEAD~40 HEAD --recipe aspell
recipe	kind	name	change	value	from	to
aspell	file	recipes-support/aspell/aspell_0.60.8.3.bb	renamed	version 0.60.8.2 -> 0.60.8.3	...
aspell	var	SRC_URI[sha256sum] =	changed	"57fe4863..." -> "0534eae1..."	...

$ sous-chef diff meta yocto-6.0 HEAD --all --format json --output meta.json
```

### `scaffold`

Creates a `recipe`, `bbappend`, `layer`, `class` or `inc_split`. It only shows the files, unless
`--write` is given, and writes only to layers in `writable_layers`. `--option KEY=VALUE` gives details
(the keys of each kind are in [mcp-tools.md](mcp-tools.md#scaffold)); a value may be JSON. `where`
creates nothing: it says where a change belongs.

```console
$ sous-chef scaffold recipe libfoo --in-layer meta-demo --recipe-version 1.2 --option category=support --option build=cmake --option license=MIT --option depends=zlib --option source=https://example.org/libfoo-1.2.tar.gz
action  path                                            lines
create  meta-demo:recipes-support/libfoo/libfoo_1.2.bb  10
...
--- create meta-demo:recipes-support/libfoo/libfoo_1.2.bb
SUMMARY = "libfoo"
LICENSE = "MIT"
# sous-chef: supply LIC_FILES_CHKSUM, e.g. "file://LICENSE;md5=<md5sum of the file>"

DEPENDS = "zlib"

SRC_URI = "https://example.org/${BP}.tar.gz"
# sous-chef: supply SRC_URI[sha256sum], the sha256 of the tarball

inherit cmake

$ sous-chef scaffold bbappend busybox --in-layer meta-demo --option 'set={"CFLAGS:append":" -Os"}' --write
$ sous-chef scaffold layer meta-new
$ sous-chef scaffold where --option intent=add-package-to-image --option package=nano --option image=core-image-minimal
note: where: a bbappend in meta-demo: recipes-core/images/core-image-minimal_%.bbappend (or an image
  recipe of your own that requires meta:recipes-core/images/core-image-minimal.bb)
...
```

### `audit`

One report in Markdown (or `--format json`) over every layer of a repository: releases, structure, lint
findings, parse problems. Slow on a large workspace, as it lints all layers (about 50 s for this one).

```console
$ sous-chef audit . --output audit.md
$ sous-chef audit --migrate-to wrynose
```

## Kernel and other Kconfig recipes

### `kconfig`

The configuration fragments the kernel merges, in order. With an option: who sets it, what it depends
on, and what the built `.config` has. `--show unmet` lists every option that did not end up as asked.
`--recipe` takes BusyBox, U-Boot or another kernel. Fragments from the kernel's own metadata and the
`.config` need an unpacked or built kernel.

```console
$ sous-chef kconfig
kernel-meta:ktypes/base/base.cfg
  order: 1   kind: non-hardware   options: 112   from: KMACHINE qemux86-64
  loc: build:conf/local.conf:1
...

$ sous-chef kconfig CONFIG_USB_ACM
asked for: no file listed here sets CONFIG_USB_ACM
built: CONFIG_USB_ACM=n
defined: drivers/usb/class/Kconfig:7 tristate, depends on USB_SUPPORT && USB && TTY
to set it: a fragment is enough, what it depends on is set
...

$ sous-chef kconfig --show unmet
option                       asked  built  why                          set in
CONFIG_CPU_FREQ_DEFAULT_GOV  y      n      depends on                   kernel-meta:features/power/
_ONDEMAND                                  !(X86_INTEL_PSTATE && SMP)   intel.cfg:17
                                           (X86_INTEL_PSTATE=y, SMP=y)
...

$ sous-chef kconfig --recipe busybox
```

### `devicetree`

The device trees a machine builds. With `--tree`: the files it is made of. With a node (a path, a
label, an alias, or part of a name or `compatible`): every statement that sets it, in the kernel, a
patch or your layer, and which one counts. Needs the unpacked kernel (`bitbake -c patch
virtual/kernel`).

```console
$ sous-chef devicetree --machine beaglebone-yocto
ti/omap/am335x-boneblack.dtb
  recipe: linux-yocto   source: kernel:arch/arm/boot/dts/ti/omap/am335x-boneblack.dts   from: kernel
  loc: meta-yocto-bsp:conf/machine/beaglebone-yocto.conf:27
...

$ sous-chef devicetree uart0 --machine beaglebone-yocto
status      property    value             set in                                                        from
applied     compatible  "ti,am3352-uart"  kernel:arch/arm/boot/dts/ti/omap/am33xx-l4.dtsi:203           kernel
overridden  status      "disabled"        kernel:arch/arm/boot/dts/ti/omap/am33xx-l4.dtsi:207           kernel
applied     status      "okay"            kernel:arch/arm/boot/dts/ti/omap/am335x-bone-common.dtsi:195  kernel
...
used by: /chosen stdout-path, /aliases serial0

$ sous-chef devicetree --tree am335x-boneblack --machine beaglebone-yocto
$ sous-chef devicetree ti,tmp102
```

## After a build

These read what BitBake left in the build directory.

### `image`

The packages of a built image, largest first, and why each is there. With a package: the whole chain
from the image to it. `--show changes` compares two builds (needs `buildhistory`; `--from` and `--to`
choose others than the last two).

```console
$ sous-chef image core-image-minimal libkmod2
packagegroup-core-boot
  step: 1   because: IMAGE_INSTALL   loc: meta:recipes-core/images/core-image-minimal.bb:3
eudev
  step: 2   because: RDEPENDS of packagegroup-core-boot
  loc: meta:conf/distro/include/init-manager-sysvinit.inc:6
libkmod2
  step: 3   because: RDEPENDS of eudev   loc: added by do_package
...

$ sous-chef image core-image-minimal
$ sous-chef image core-image-minimal --show changes
change  package                KiB before  KiB after  KiB
added   nano                   -           470        +470
added   libncursesw5           -           206        +206
...
```

`--show preview` gives what a build would install now, without building: the differences from the last
image, or the whole list if there is none. `--add` tries a package without changing a file, and a package
name shows why that one would be there.

```console
$ sous-chef image core-image-minimal --add openssh
change   package   bytes    recipe   because
add      openssh   -        openssh  trial
add      openssh-scp   -    openssh  RDEPENDS of openssh
...
perhaps  libssl3   1064792  openssl  DEPENDS of openssh
...
note: not built yet, so their size and the libraries they link to are not known: openssh; ...

$ sous-chef image core-image-minimal libz1 --show preview
```

`--update LAYER=REV` gives what moving a layer to another git revision does to the image: packages, recipe
versions, CVEs that are patched now, licences, and what would stop the build. Fetch first; nothing is
checked out. For an update you have already made, give `LAYER=OLD..NEW`.

```console
$ git -C ../openembedded-core fetch
$ sous-chef image core-image-minimal --update openembedded-core=origin/wrynose
recipe              change   detail                              loc
linux-yocto         version  6.18.48+git -> 6.18.59+git          meta:recipes-kernel/linux/linux-yocto_6.18.bb
openssl             version  3.5.8 -> 3.5.9                      meta:recipes-connectivity/openssl/openssl_3.5.9.bb
util-linux          cve      patched: CVE-2026-78408, CVE-2026-78410  ...
expat (build only)  version  2.7.5 -> 2.8.3                      ...
...
core-image-minimal: 41 packages -> 41; 5 of its recipes change, and ...

$ sous-chef image core-image-minimal --update meta=HEAD~20..HEAD
```

`--show licenses` and `--show cves` review what the image ships, also before it is built. A pattern
narrows the licences, and a CVE id asks about that one.

```console
$ sous-chef image core-image-minimal --show licenses
license            packages  recipes
GPL-2.0-only       15        base-files, base-passwd, busybox, glibc, ...
LGPL-2.1-or-later  8         acl, attr, eudev, glibc, kmod, util-linux
...

$ sous-chef image core-image-minimal 'GPL-3*' --show licenses
package  recipe  license       loc
nano     nano    GPL-3.0-only  meta-oe:recipes-support/nano/nano_9.0.bb
tar      tar     GPL-3.0-only  meta:recipes-extended/tar/tar_1.35.bb
...

$ sous-chef image core-image-minimal --show cves
$ sous-chef image core-image-minimal CVE-2026-78408
recipe      version  state    detail                          loc
util-linux  2.41.6   Patched  patched: CVE-2026-78408.patch   meta:recipes-core/util-linux/util-linux_2.41.6.bb
```

The metadata only names CVEs somebody has dealt with. Which ones are open comes from the CVE report of a
build (`sbom-cve-check`, or `cve-check` in older releases); without one, `open` is `?`.

Libraries and sizes come from the last build of each recipe. `perhaps` is a library that a recipe not
built yet may link to.

### `pkgdata`

Which package and recipe ship a file. With `--package`: what a package holds; with `--recipe`: the
recipe's packages.

```console
$ sous-chef pkgdata '*/libz.so*'
path                           package                        recipe  loc
/usr/lib/libz.so.1             zlib (runtime name libz1)      zlib    FILES:zlib
                                                                      meta:conf/bitbake.conf:338-347
...

$ sous-chef pkgdata --package busybox
$ sous-chef pkgdata --recipe zlib
```

### `log`

The first error in a failed task's log. Without arguments: the last failure. The whole log is behind the
handle (`h:...`), for `slice`.

```console
$ sous-chef log
field    value
recipe   core-image-minimal
task     do_create_image_sbom_spdx
error    no error lines recognised; slice the log
handle   h:20e184d53c
...

$ sous-chef log busybox compile
```

### `sigs`

Why a task ran again: what differs between its last two signatures. It runs `bitbake-diffsigs`, which
builds nothing.

```console
$ sous-chef sigs busybox compile
kind  item                detail                                                                 loc
task  busybox:do_compile  only one signature: nothing to compare (the task has run once with     -
                          these inputs, or older signatures were cleaned)
...
```

### `slice`

Part of an output that another command stored under a handle. Handles expire; run the command again for
a new one.

```console
$ sous-chef slice h:20e184d53c --grep NOTE
line	text
809	NOTE: Using umask 2 (not 22) for sstate packaging

$ sous-chef slice h:20e184d53c --lines 1-40
$ sous-chef slice h:20e184d53c --failures
```

## sous-chef itself

### `status`

The layers, release, build directory and settings sous-chef found. The place to look when an answer
surprises you.

```console
$ sous-chef status
field                value
version              0.1.0
state                ready
release              wrynose (LAYERSERIES_CORENAMES)
layers               13
...
```

### `index`

Brings the index up to date and says what changed. Every command does so by itself; this is for a first
run ahead of time.

```console
$ sous-chef index
scanned 4260 files, reindexed 0, removed 0 in 22 ms (~/.cache/sous-chef/166fc17d3d011624/index.sqlite)
```

### `serve`

The MCP server on stdin and stdout, for an AI assistant. The assistant starts it:

```console
$ claude mcp add sous-chef -- sous-chef serve
```

### `hook`

Called by Claude Code's hooks, not by hand: reads one event as JSON and answers with a hint, or nothing.
The plugin sets it up ([plugin/README.md](../plugin/README.md)).
