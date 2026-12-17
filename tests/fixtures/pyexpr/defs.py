# Class functions for the oracle: python runs them as they are, sous-chef interprets their text
# (`eval::pydef`). Each takes `d`, or is called by one that does.

def f_prefix(d):
    v = d.getVar('V')
    if v.startswith('a'):
        return v[1:]
    elif v.startswith("x11"):  # a comment: "with quotes'
        return v[3:]
    return v

def f_docstring(d):
    """"
        Four quotes, and a word: for x in y
    """
    import re
    return re.sub(r"[-_. ]+", "-", d.getVar('V')).lower()

def f_first(d):
    package = d.getVar('V')
    return 'https://x/%s/%s;n=%s' % (package[0], package,
                                     d.getVar('W'))

def f_loop(d):
    out = []
    for w in (d.getVar('V') or "").split():
        if w == 'wayland':
            continue
        if w == 'opengl':
            break
        out.append(w + '-x')
    return ' '.join(out)

def f_loop_reversed(d):
    out = []
    for w in d.getVar('V').split()[::-1]: out.append(w)
    return ' '.join(out)

def f_return_in_loop(d):
    for i in d.getVar('V').split():
        for j in d.getVar('W').split():
            if i == j:
                return i
    else_value = 'none'
    return else_value

def f_no_return(d):
    if d.getVar('V'):
        pass

def f_unset_local(d):
    if d.getVar('V'):
        x = 1
    return x

def f_tuple(d):
    a, b = d.getVar('V'), d.getVar('W')
    a, b = b, a
    return "%s/%s" % (a, b)

def f_unpack(d):
    (a, b) = d.getVar('V').split(' ')
    return a + '+' + b

def f_partition(d):
    (head, sep, tail) = d.getVar('V').partition('-')
    (h2, s2, t2) = d.getVar('V').rpartition('.')
    return '|'.join([head, sep, tail, h2, s2, t2])

def f_returns_tuple(d):
    return d.getVar('V'), 1

def f_helper(text, suffix='-s', twice=False):
    if twice:
        return text + suffix + suffix
    return text + suffix

def f_calls(d):
    return f_helper(d.getVar('V')) + f_helper(d.getVar('W'), twice=True) + f_helper('z', 'y')

def f_calls_wrong(d):
    return f_helper(d.getVar('V'), '', False, 1)

def f_recursive(text, n):
    if n == 0:
        return text
    return f_recursive(text + '.', n - 1)

def f_calls_recursive(d):
    return f_recursive(d.getVar('V') or '', 3)

def f_endless(d):
    return f_endless(d)

def f_raise(d):
    v = d.getVar('V')
    if v == 'a': return 'known'
    elif v == '1':
        return 'one'
    raise bb.parse.SkipRecipe("unknown %s" % v)

def f_try(d):
    if d.getVar('V') == 'a':
        return 'a'
    try:
        return d.getVar('V')[0]
    except Exception:
        return 'error'

def f_add_string(d):
    s = d.getVar('V')
    s += ' ' + d.getVar('W')
    return s

def f_add_list(d):
    s = ['x']
    s += d.getVar('V').split()
    s.extend(d.getVar('W').split())
    s[0] = 'y'
    s[-1] = 'z'
    return s[0] + str(len(s)) + ''.join(s)

def f_add_list_string(d):
    s = ['x']
    s += d.getVar('V')
    return ','.join(s)

def f_item_missing(d):
    s = d.getVar('V').split()
    s[2] = 'x'
    return ' '.join(s)

def f_alias(d):
    a = ['1']
    b = a
    b.append('2')
    return ' '.join(a)

def f_alias_add(d):
    a = ['1']
    b = a
    b += ['2']
    return ' '.join(a)

def f_alias_or(d):
    a = ['1']
    b = (d.getVar('NOTHING') or a)
    a.append('2')
    return ' '.join(b)

def f_alias_nested(d):
    a = ['1']
    b = [a, a]
    a.append('2')
    return ' '.join(b[0])

def f_alias_item(d):
    b = [['1'], ['2']]
    for x in b:
        x.append('3')
    y = b[0]
    y.append('4')
    return ' '.join(b[0])

def f_grow(items):
    items.append('g')
    return len(items)

def f_alias_argument(d):
    a = d.getVar('V').split()
    n = f_grow(a)
    return str(n) + ' '.join(a)

def f_same(items):
    return items

def f_alias_returned(d):
    a = ['1']
    b = f_same(a)
    b.append('2')
    return ' '.join(a)

def f_grow_in_loop(d):
    a = ['1', '2']
    for x in a:
        if len(a) < 6:
            a.append(x)
    return ' '.join(a)

def f_comprehensions(d):
    words = d.getVar('V').split()
    skip = 'x11'
    more = [w + skip for w in words if w != skip if len(w) > 1]
    pairs = ["%s=%s" % (a, b) for a, sep, b in [w.partition('i') for w in words] if b]
    return ' '.join(more) + '|' + ','.join(w[0] for w in words) + '|' + ' '.join(pairs)

def f_comp_scope(d):
    w = 'outer'
    x = [w for w in d.getVar('V').split()]
    return w + str(len(x))

def f_any(d):
    words = (d.getVar('V') or '').split()
    return "%s %s %s" % (any(w.startswith('x') for w in words),
                         all(len(w) == 1 for w in words), any([]))

def f_nested_if(d):
    v = d.getVar('V')
    if not v:
        if v is None:
            return 'none'
        else:
            return 'empty'
    elif v is not None and len(v) > 3:
        if 'x' in v: return 'x'
    else:
        v = v * 1 if False else v
    return 'end ' + v

def f_lines(d):
    v = d.getVar('V') \
        or 'default'
    table = ['a', # first
             'b']

    # a comment at another indentation
  # and another
    return (v +
            table[1])

def f_shadow(d):
    len = 'shadow'
    return len

def f_shadow_called(d):
    str = d.getVar('V')
    return str(1)

def f_hidden_later(d):
    x = bool(d.getVar('V'))
    if x:
        return sorted(['b', 'a'])[0]
    sorted = 1
    return 'no'

def f_f_string(d):
    v = d.getVar('V')
    return f"{v}-{d.getVar('W')}{{x}} {len(v or '')}"

def f_format(d):
    return "{}/{}{{}}".format(d.getVar('V'), 1)

def f_dict(d):
    if d.getVar('V') == 'a':
        return 'a'
    m = {'a b': 'x'}
    return m[d.getVar('V')]

def f_while(d):
    n = 0
    while n < 3:
        n += 1
    return str(n)

def f_count(d):
    n = 0
    for c in d.getVar('V'):
        if c == ' ':
            n += 1
    return n

def f_loop_variable(d):
    last = ''
    for x in d.getVar('V').split():
        last = x
    return last + x

def f_loop_else(d):
    for x in d.getVar('V').split():
        if x == 'b':
            break
    else:
        return 'no b'
    return 'b'

def f_set(d):
    return ' '.join(sorted(set(d.getVar('V').split())))

def f_getvar_flag(d):
    return (d.getVarFlag('V', 'f') or 'unset') + d.expand('${W}')

def f_chained(d):
    a = b = d.getVar('V')
    return a

def f_default_list(x, items=[]):
    items.append(x)
    return ' '.join(items)

def f_calls_default_list(d):
    return f_default_list('a') + f_default_list('b')

def f_paths(d):
    v, w = d.getVar('V'), d.getVar('W')
    p = os.path.join('/a/b/', v, '..', w)
    return ':'.join([p, os.path.normpath(p), os.path.basename(p), os.path.dirname(p)])

def f_semicolon(d):
    a = 1; b = 2
    return a + b

def f_lambda(d):
    return (lambda x: x + 'l')(d.getVar('V'))

def f_walrus(d):
    if (n := len(d.getVar('V'))) > 2:
        return n
    return -n

def f_global(d):
    global G
    G = 1
    return G

def f_colon_string(d):
    if d.getVar('V') == 'a:b' or ':' in d.getVar('V'): return 'colon: yes'
    for i in ['x:y', 'if a: b']: pass
    return i

def f_other_d(e):
    return e.getVar('V')

def f_calls_other_d(d):
    return f_other_d(d)

def f_no_d():
    return d.getVar('V')

def f_compare(d):
    a = d.getVar('V').split()
    return a[:2] == ['a', 'b'] or a[0] in ('1', '10') and len(a) >= 1

def f_append_expression(d):
    a = []
    a.append(d.getVar('V')) or a.append('never')
    return len(a)

def f_bool_add(d):
    n = True
    n += 1
    return n

def f_strip(d):
    v = d.getVar('V')
    return '[' + v.lstrip() + '][' + v.rstrip() + '][' + v.rstrip('b ') + '][' + v.lstrip('1.') + ']'

def f_delete(d):
    a = ['x', 'y']
    del a[0]
    return a[0]

def f_slice_assign(d):
    a = ['x', 'y']
    a[0:1] = ['z', 'z']
    return ''.join(a)

def f_two_appends(d):
    a = []
    a.append(str(len(a))); a.append('b')
    return ''.join(a)

def f_list_in_list(d):
    a = []
    for w in d.getVar('V').split():
        row = [w]
        row.append('r')
        a.append(row)
    return '/'.join([''.join(r) for r in a])

def f_row_reused(d):
    a = []
    row = []
    for w in d.getVar('V').split():
        a.append(row)
        row.append(w)
    return '/'.join([''.join(r) for r in a])
