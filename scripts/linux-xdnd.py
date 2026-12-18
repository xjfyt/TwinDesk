"""Adapt the pinned TwinDesk X11 helper in the temporary build tree only."""
from pathlib import Path
import sys


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise SystemExit("Unexpected TwinDesk Linux helper revision: " + old[:60])
    return text.replace(old, new)


root = Path(sys.argv[1])
drop = (root / "drop.c").read_text(encoding="utf-8")
capture = (root / "capture.c").read_text(encoding="utf-8")
drop = replace_once(drop, "static int dragFiles = 1;", "static int dragFiles;")
drop = replace_once(drop, 'jbool(c, "dragFiles", 1)', 'jbool(c, "dragFiles", 0)')
drop = replace_once(drop, "int back = !capturing && backSide != SIDE_NONE;",
                    """if (!dragFiles && !taken) { if (shown) { reset(); hide(); } return; }
  int back = !capturing && backSide != SIDE_NONE;""")
drop = replace_once(drop, "XConvertSelection(dpy_in, A_SELECTION,",
                    "XDeleteProperty(dpy_in, strip, A_PROP);\n      XConvertSelection(dpy_in, A_SELECTION,")

# Preserve the URI authority and escapes for Rust validation. Never silently
# remove bad bytes or send a subset of a rejected selection.
begin = drop.index("// file:///a%20b")
end = drop.index("static void got_uris", begin)
drop = drop[:begin] + r'''
static int put_path(char *out, size_t cap, size_t *len, const char *uri, size_t n, int first) {
  if (!n || *len + n * 3 + 4 > cap) return 0;
  char *o = out + *len;
  if (!first) *o++ = ',';
  *o++ = '"';
  const char hex[] = "0123456789ABCDEF";
  for (size_t i = 0; i < n; i++) {
    unsigned char c = (unsigned char)uri[i];
    if (c < 32 || c == 127) return 0;
    if (c >= 128) { *o++ = '%'; *o++ = hex[c >> 4]; *o++ = hex[c & 15]; }
    else { if (c == '"' || c == '\\') *o++ = '\\'; *o++ = (char)c; }
  }
  *o++ = '"';
  *len = (size_t)(o - out);
  return 1;
}

''' + drop[end:]
drop = replace_once(drop, 'if (fmt != 8 || type == atom("INCR"))',
                    'if (fmt != 8 || type != A_URIS || after || n > 128 * 1024)')
drop = replace_once(drop, "char *out = malloc(cap);",
                    "char *out = malloc(cap);\n  if (!out) { XFree(data); return; }")
drop = replace_once(drop, "if (l && s[0] != '#' && put_path(out, cap, &len, s, l, count == 0)) count++;",
                    """if (l && s[0] != '#') {
      if (count >= 10000 || !put_path(out, cap, &len, s, l, count == 0)) { count = 0; break; }
      count++;
    }""")
drop = replace_once(drop, "if (e->xselection.property != None) got_uris();",
                    """if (shown && source && dragFiles && requested && !taken && hasUris &&
        e->xselection.property == A_PROP && e->xselection.selection == A_SELECTION &&
        e->xselection.target == A_URIS && XGetSelectionOwner(dpy_in, A_SELECTION) == source) got_uris();""")
drop = replace_once(drop, "XQueryPointer(dpy_in, root_in, &rr, &cr, &x, &y, &wx, &wy, &m);",
                    """if (!XQueryPointer(dpy_in, root_in, &rr, &cr, &x, &y, &wx, &wy, &m) ||
        !(m & Button1Mask) || x < sx || x >= sx + sw || y < sy || y >= sy + sh ||
        !screens_on_outer_edge(x, y, stripSide)) { free(out); return; }""")
if capture.count(r'\"paths\":%s') != 3:
    raise SystemExit("Unexpected TwinDesk Linux drag event format")
capture = capture.replace(r'\"paths\":%s', r'\"uris\":%s')
(root / "drop.c").write_text(drop, encoding="utf-8")
(root / "capture.c").write_text(capture, encoding="utf-8")
