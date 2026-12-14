package org.andromeda.link.files

import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import org.andromeda.link.LinkApplication
import org.andromeda.link.R
import org.andromeda.link.capture.desktopName
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Sheet
import org.andromeda.link.ui.theme.LinkTheme

/** Prompts the user to turn on Files (`browse`) for a desktop, asking media permissions first when missing. */
class SharingAskActivity : ComponentActivity() {
    private val container get() = (application as LinkApplication).container
    private val requests get() = container.sharingRequests
    private var answered = false

    private val askMedia =
        registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
            finishWith(container.files.mediaAccess() != MediaAccess.None)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val desktopId = intent.getStringExtra(SharingRequests.EXTRA_DESKTOP)
        if (desktopId == null) {
            finish()
            return
        }
        if (intent.getBooleanExtra(EXTRA_ASKED, false)) {
            if (savedInstanceState == null) allow()
            return
        }
        val name = desktopName(container.repository, desktopId)
        setContent {
            LinkTheme {
                Box(Modifier.fillMaxSize()) {
                    Sheet(
                        open = true,
                        onDismiss = { finish() },
                        title = stringResource(R.string.sharing_ask_photos_title, name),
                        subtitle = stringResource(R.string.sharing_ask_photos_body, name),
                    ) {
                        Capsule(
                            stringResource(R.string.sharing_ask_allow),
                            { allow() },
                            Modifier.fillMaxWidth(),
                            kind = CapsuleKind.Primary,
                            large = true,
                        )
                        Capsule(
                            stringResource(R.string.sharing_ask_deny),
                            { finishWith(false) },
                            Modifier.fillMaxWidth(),
                            large = true,
                        )
                    }
                }
            }
        }
    }

    private fun allow() {
        if (container.files.mediaAccess() != MediaAccess.None) {
            finishWith(true)
        } else {
            askMedia.launch(PhoneFiles.mediaPermissions)
        }
    }

    private fun finishWith(allowed: Boolean) {
        if (answered) return
        answered = true
        intent.getStringExtra(SharingRequests.EXTRA_DESKTOP)?.let { requests.answer(it, allowed) }
        finish()
    }

    companion object {
        private const val EXTRA_ASKED = "asked"

        fun intent(
            context: Context,
            desktopId: String,
            asked: Boolean,
        ): Intent =
            Intent(context, SharingAskActivity::class.java)
                .putExtra(SharingRequests.EXTRA_DESKTOP, desktopId)
                .putExtra(EXTRA_ASKED, asked)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }
}
