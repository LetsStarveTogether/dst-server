"""Keep native cleanup alive through repeated cancellation of its caller."""

from asyncio import CancelledError, ensure_future, shield
from collections.abc import Awaitable


async def finish[T](cleanup: Awaitable[T], *, propagating: bool = False) -> T:
    """Wait for cleanup and preserve the first cancellation unless cleanup fails."""
    task = ensure_future(cleanup)
    cancelled = None
    while not task.done():
        try:
            await shield(task)
        except CancelledError as error:
            if not propagating and cancelled is None:
                cancelled = error
    result = task.result()
    if cancelled is not None:
        raise cancelled
    return result
