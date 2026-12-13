package org.andromeda.link.core.data

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** One platform lock, shared only by live native discovery leases. The callbacks own platform error handling. */
internal class MulticastReception(
    private val scope: CoroutineScope,
    private val acquireLock: () -> Boolean,
    private val releaseLock: () -> Boolean,
) {
    private var scans = 0
    private var retry: Job? = null

    @Synchronized
    fun acquire(): Boolean {
        if (scans == 0) {
            if (!acquireLock()) return false
            clearRetry()
        }
        scans++
        return true
    }

    @Synchronized
    fun release() {
        if (scans == 0) return
        scans--
        if (scans != 0) return

        if (releaseLock()) {
            clearRetry()
        } else if (retry == null) {
            retry =
                scope.launch {
                    val self = coroutineContext[Job]
                    for (delayMs in releaseRetryDelaysMs) {
                        delay(delayMs)
                        synchronized(this@MulticastReception) {
                            // A scan may have reused the lock and cancelled this retry while it waited for the monitor.
                            if (retry !== self || scans != 0) return@launch
                            if (releaseLock()) {
                                retry = null
                                return@launch
                            }
                        }
                    }
                    synchronized(this@MulticastReception) {
                        if (retry === self) retry = null
                    }
                }
        }
    }

    private fun clearRetry() {
        retry?.cancel()
        retry = null
    }

    private companion object {
        // Do not poll or hold an indefinite timer in the background. Retry only a failed last release.
        val releaseRetryDelaysMs = longArrayOf(250, 1_000, 4_000)
    }
}
