"""Render the website-only listener into the existing single-file Nginx mount."""
import re

BEGIN = '# BEGIN TESTFLYING MANAGEMENT WEBSITE\n'
END = '# END TESTFLYING MANAGEMENT WEBSITE\n'


def retire_management_routes(original, old_fragment, new_fragment):
    """Close legacy management paths, preserving business proxy blocks byte-for-byte."""
    old_block = BEGIN + old_fragment.rstrip() + '\n' + END
    new_block = BEGIN + new_fragment.rstrip() + '\n' + END
    if original.count(old_block) != 1 or original.count(BEGIN) != 1 or original.count(END) != 1:
        raise RuntimeError('Website block differs from the verified publication')
    legacy, suffix = original.split(old_block)
    legacy += suffix
    if '/store-api/connector-setup' in legacy:
        raise RuntimeError('Legacy management already has explicit routes; review first')
    pattern = r'(?m)^([ \t]*)location /store-api/ \{'
    if len(re.findall(pattern, legacy)) != 2:
        raise RuntimeError('Expected exactly the verified HTTP and HTTPS business proxies')
    def close_management(match):
        indent = match.group(1)
        return (indent + '# Management is served only on the public website listener.\n'
                + indent + 'location = /store-api/connector-setup { return 404; }\n'
                + indent + 'location ^~ /store-api/connector-setup/ { return 404; }\n\n'
                + match.group(0))
    # Only insert deny locations next to the two existing proxies; never rewrite them.
    updated = original.replace(old_block, new_block, 1)
    return re.sub(pattern, close_management, updated)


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
