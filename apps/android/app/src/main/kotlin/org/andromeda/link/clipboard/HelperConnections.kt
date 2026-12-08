package org.andromeda.link.clipboard

/** Both live provider pipes already prove ownership. A new pipe needs a fresh process lookup. */
internal sealed interface HelperConnections {
    data object Healthy : HelperConnections

    data object Absent : HelperConnections

    data class Repair(
        val owner: String,
        val clipboard: Boolean,
        val startInput: Boolean,
        val stopOldInput: Boolean,
    ) : HelperConnections
}

internal fun helperConnections(
    clipboardOwner: String?,
    clipboardOpen: Boolean,
    inputOwner: String?,
    inputOpen: Boolean,
    lookup: () -> String?,
): HelperConnections {
    if (clipboardOpen && inputOpen && clipboardOwner == inputOwner) return HelperConnections.Healthy
    val pid = lookup() ?: return HelperConnections.Absent
    return HelperConnections.Repair(
        owner = pid,
        clipboard = !clipboardOpen || clipboardOwner != pid,
        startInput = !inputOpen,
        // Let the old reader finish before a new one takes over its screen and input cleanup.
        stopOldInput = inputOpen && inputOwner != pid,
    )
}
