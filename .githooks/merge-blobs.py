"""Print, as text, the binary files a merge commit changed, for pre-push to scan.

Usage: merge-blobs.py <check_privacy.py> <merge commit>

pre-push scans a merge through git's combined diff, which shows the lines the
merge itself resolved. git renders a binary file there as one line ("Binary
files differ"), so a private value that reached a UTF-16 file (a Windows task
export or .reg file) only by resolving a merge conflict would go unread. This
lists the files whose content differs from every parent, keeps those git treats
as binary, and decodes each one with the scanner's own decode_bytes. Text files
are left to the combined diff, so a merge from upstream is not re-read whole.

Paths are never passed back to git: blobs are read by the object id the raw
combined diff gives, so no filename can be misread as a pattern. Output is
UTF-8, which the scanner's --message mode reads. Each line starts with a space,
because --message skips lines beginning with '#' and a file's own comment lines
must still be read. Exits 2 when git cannot be read, so the hook fails closed.
"""
import importlib.util
import subprocess
import sys


def git(*args):
    proc = subprocess.run(["git"] + list(args), capture_output=True)
    if proc.returncode != 0:
        sys.stderr.write("merge-blobs: git {} failed\n".format(" ".join(args[:2])))
        sys.exit(2)
    return proc.stdout


def merge_results(merge):
    """(path, result blob id) for each file that differs from every parent.

    `git diff-tree -c --raw -z` writes `::<modes> <ids> <status>` then the path,
    each NUL-terminated; the last mode and id are the merge's own. A file the
    merge deleted has an all-zero mode and is left out."""
    fields = [f for f in git("diff-tree", "-r", "-c", "--raw", "-z", "--no-commit-id",
                             merge).split(b"\0")]
    out, i = [], 0
    while i < len(fields):
        head = fields[i].decode("ascii", "replace")
        if not head.startswith(":"):
            i += 1
            continue
        path = fields[i + 1].decode("utf-8", "surrogateescape")
        i += 2
        parts = head.lstrip(":").split()
        parents = len(head) - len(head.lstrip(":"))
        modes, ids = parts[:parents + 1], parts[parents + 1:2 * parents + 2]
        if len(ids) != parents + 1:
            sys.stderr.write("merge-blobs: cannot parse the combined diff of {}\n".format(merge))
            sys.exit(2)
        if set(modes[-1]) == {"0"}:
            continue  # deleted by the merge
        if modes[-1] == "160000":
            continue  # a submodule commit, not a file
        out.append((path, ids[-1]))
    return out


def binary_paths(merge):
    """Paths git counts as binary between the first parent and the merge."""
    found = set()
    for rec in git("diff", "--numstat", "-z", "--no-renames", merge + "^1",
                   merge).split(b"\0"):
        parts = rec.lstrip(b"\n").split(b"\t", 2)
        if len(parts) == 3 and parts[0] == b"-" and parts[1] == b"-":
            found.add(parts[2].decode("utf-8", "surrogateescape"))
    return found


def main():
    scanner_path, merge = sys.argv[1], sys.argv[2]
    spec = importlib.util.spec_from_file_location("check_privacy", scanner_path)
    scanner = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(scanner)

    binary = binary_paths(merge)
    out = sys.stdout.buffer
    for path, blob in merge_results(merge):
        if path not in binary:
            continue  # text: the combined diff already showed its resolved lines
        text = scanner.decode_bytes(git("cat-file", "blob", blob))
        if text is None:
            continue  # genuinely binary, as the scanner itself would skip it
        lines = [" file " + path] + [" " + line for line in text.splitlines()]
        out.write(("\n".join(lines) + "\n").encode("utf-8", "replace"))
    out.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
