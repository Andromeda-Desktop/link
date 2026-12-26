package org.andromeda.link.core.data

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * The transfers that run now. A short one can end before the call that started it returns with its id, so the latest
 * ends are kept, and a start after its own end adds nothing.
 */
internal class ActiveTransfers {
    private val _ids = MutableStateFlow<Set<String>>(emptySet())
    private val ended = ArrayDeque<String>()

    val ids: StateFlow<Set<String>> = _ids.asStateFlow()

    @Synchronized
    fun started(id: String) {
        if (id !in ended) _ids.value += id
    }

    @Synchronized
    fun ended(id: String) {
        _ids.value -= id
        ended.addLast(id)
        if (ended.size > KEPT) ended.removeFirst()
    }

    private companion object {
        const val KEPT = 64
    }
}
