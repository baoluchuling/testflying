"""Render the website-only listener into the existing single-file Nginx mount."""
import re

BEGIN = '# BEGIN TESTFLYING MANAGEMENT WEBSITE\n'
END = '# END TESTFLYING MANAGEMENT WEBSITE\n'


def add_listener(original, fragment):
    block = BEGIN + fragment.rstrip() + '\n' + END
    if BEGIN in original or END in original:
        if original.count(block) == 1 and original.count(BEGIN) == original.count(END) == 1:
            return original
        raise RuntimeError('Existing website configuration differs; review before replacing')
    if re.search(r'\blisten\s+[^;\n]*\b8443\b', original):
        raise RuntimeError('Port 8443 already has an Nginx listener')
    if len(re.findall(r'(?m)^[ \t]*http[ \t]*\{', original)) != 1:
        raise RuntimeError('Expected a single existing HTTP configuration')
    ending = re.search(r'\n\}[ \t]*\n?\Z', original)
    if not ending:
        raise RuntimeError('Unrecognized Nginx configuration ending')
    # No rewriting of old server blocks, limits, certificates or ACME routes.
    return original[:ending.start()] + '\n' + block + original[ending.start():]
