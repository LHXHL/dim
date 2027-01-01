"""Platform-neutral selection of functions from observed executable pages."""

import bisect

# A function used by all three flows is placed before one used by two, and a
# startup/shutdown function before one used only by the TUI or the conversation.
PRIORITY = {mask: index for index, mask in enumerate([7, 3, 5, 1, 6, 2, 4])}


def ranks(functions, pages, page_size):
    """Return ``(priority, start, name)`` for functions touching an observed page."""
    ranked = []
    for start, end, name in functions:
        mask = sum(
            1 << index
            for index, used in enumerate(pages)
            if bisect.bisect_left(used, start // page_size)
            < bisect.bisect_left(used, (end + page_size - 1) // page_size)
        )
        if mask:
            ranked.append((PRIORITY[mask], start, name))
    if not ranked:
        raise ValueError("training selected no linkable functions")
    return sorted(ranked)


def unique_functions(functions):
    """Drop names repeated at different addresses, which an order file cannot disambiguate."""
    starts = {}
    for start, _, name in functions:
        starts.setdefault(name, set()).add(start)
    return [function for function in functions if len(starts[function[2]]) == 1]
