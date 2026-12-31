package org.andromeda.link.ui

import android.content.res.Resources
import org.andromeda.link.R
import org.andromeda.link.core.domain.LinkFailure

fun LinkFailure.text(resources: Resources): String =
    when (this) {
        LinkFailure.WrongCode -> resources.getString(R.string.failure_wrong_code)
        LinkFailure.Unpaired -> resources.getString(R.string.failure_unpaired)
        LinkFailure.Unreachable -> resources.getString(R.string.failure_unreachable)
        LinkFailure.LocalNetworkBlocked -> resources.getString(R.string.failure_local_network)
        is LinkFailure.Rejected -> resources.getString(R.string.failure_rejected, reason)
        is LinkFailure.Other -> resources.getString(R.string.failure_other, message)
    }
