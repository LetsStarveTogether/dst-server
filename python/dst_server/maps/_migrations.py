"""Directed portal bindings in saved worlds."""

lazy from collections.abc import Iterable

lazy from dst_server import _native
lazy from dst_server.saves import SavedEntity

lazy from ._api import Point


def migrations(
    source_id: str,
    source: Iterable[SavedEntity],
    target_id: str,
    target: Iterable[SavedEntity],
) -> list[tuple[Point, Point]]:
    """Match saved portals using native shard IDs.

    Pass the selected entities from query_entities(include_data=True).
    Saved bindings do not establish that a portal is currently usable.
    Missing binding data or ambiguous matches raise DstError.

    Returns
    -------
    list
        Directed pairs of portal centers in source order.
    """
    return _native.map_migrations(
        source_id,
        [entity.to_dict() for entity in source],
        target_id,
        [entity.to_dict() for entity in target],
    )
