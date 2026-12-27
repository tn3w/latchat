// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.os.Build
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.QrCode
import androidx.compose.material3.Button
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import uniffi.latchat.Device
import uniffi.latchat.Mailbox
import uniffi.latchat.NotificationDetail
import uniffi.latchat.Settings

val TIMERS = listOf(
    0u to R.string.timer_off,
    30u to R.string.timer_seconds,
    300u to R.string.timer_minutes,
    3_600u to R.string.timer_hour,
    86_400u to R.string.timer_day,
    604_800u to R.string.timer_week,
    2_419_200u to R.string.timer_month,
)

private val DETAILS = listOf(
    NotificationDetail.NAME_AND_TEXT to R.string.notify_text,
    NotificationDetail.NAME to R.string.notify_name,
    NotificationDetail.NOTHING to R.string.notify_nothing,
)

fun timerLabel(seconds: UInt) = TIMERS.last { it.first <= seconds }.second

@Composable
fun SettingsScreen(onBack: () -> Unit, navigate: (String) -> Unit) {
    val action = rememberAction()
    val stored by observe<Settings?>(null) { it.storedSettings() }
    val settings = stored ?: return
    val change: (Settings) -> Unit = { changed -> action { it.changeSettings(changed) } }

    Page(stringResource(R.string.settings), onBack) {
        Section(R.string.section_identity) {
            Link(R.string.public_key, R.string.public_key_hint) { navigate("key") }
            Link(R.string.devices, R.string.devices_hint) { navigate("devices") }
        }
        Section(R.string.section_chats) { ChatSettings(settings, change) }
        Section(R.string.section_security) {
            Link(R.string.app_lock, R.string.app_lock_hint) { navigate("lock") }
            SecuritySettings(settings, change)
        }
        Section(R.string.section_connection) {
            Link(R.string.servers, R.string.servers_hint) { navigate("servers") }
            Link(R.string.new_bridges, R.string.bridges_hint) { navigate("bridges") }
        }
        EraseButton()
    }
}

@Composable
private fun ChatSettings(settings: Settings, change: (Settings) -> Unit) {
    Selection(R.string.notifications, DETAILS, settings.notifications) {
        change(settings.copy(notifications = it))
    }
    Selection(R.string.default_timer, TIMERS, settings.defaultTimer) {
        change(settings.copy(defaultTimer = it))
    }
    Toggle(
        R.string.read_receipts,
        R.string.read_receipts_hint,
        settings.sendsReadReceipts,
    ) {
        change(settings.copy(sendsReadReceipts = it))
    }
    Toggle(R.string.delivery, R.string.delivery_hint, settings.confirmsDelivery) {
        change(settings.copy(confirmsDelivery = it))
    }
}

@Composable
private fun SecuritySettings(settings: Settings, change: (Settings) -> Unit) {
    // Somebody who holds the open phone for a moment must not weaken it unnoticed.
    val confirm = rememberConfirmation()
    val changeSafely = { isWeaker: Boolean, changed: Settings ->
        if (isWeaker) confirm { change(changed) } else change(changed)
    }
    Toggle(R.string.lockdown, R.string.lockdown_hint, settings.lockdown) {
        changeSafely(!it, settings.copy(lockdown = it))
    }
    Toggle(R.string.screenshots, R.string.screenshots_hint, settings.allowsScreenshots) {
        changeSafely(it, settings.copy(allowsScreenshots = it))
    }
    Toggle(R.string.keyboard, R.string.keyboard_hint, settings.allowsKeyboardLearning) {
        changeSafely(it, settings.copy(allowsKeyboardLearning = it))
    }
}

@Composable
private fun Link(title: Int, hint: Int, onClick: () -> Unit) {
    ListItem(
        onClick = onClick,
        supportingContent = { Text(stringResource(hint)) },
        colors = rowColors(),
    ) {
        Text(stringResource(title))
    }
}

@Composable
fun KeyScreen(onBack: () -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()
    val key by observe("") { it.publicKey() }
    val scan = rememberScanner { scanned ->
        action { core ->
            val contact = core.conversations()
                .filter { it.isConnectedContact }
                .find { core.verifyKey(it.id, scanned) }
            val result = if (contact == null) R.string.key_unknown else R.string.key_owner
            application.toast(result, contact?.name)
        }
    }

    Page(stringResource(R.string.public_key), onBack) {
        Text(stringResource(R.string.public_key_explanation))
        if (key.isNotEmpty()) SharedCode(key, isSecret = false)
        HorizontalDivider()
        Text(stringResource(R.string.scan_key_explanation))
        ScanButton(R.string.scan_key, scan)
    }
}

@Composable
fun DevicesScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val confirm = rememberConfirmation()
    val devices by observe<List<Device>?>(null) { it.devices() }
    val isPrimary by observe(false) { it.isPrimaryDevice() }
    val conversations by observe(null) { it.conversations() }
    var invite by remember { mutableStateOf<String?>(null) }
    val scan = rememberScanner { code -> action { it.linkTo(code, Build.MODEL) } }
    val linked = devices ?: return

    Page(stringResource(R.string.devices), onBack) {
        Text(stringResource(R.string.devices_explanation))
        if (linked.isEmpty()) {
            Illustration(R.drawable.empty_devices, stringResource(R.string.no_devices))
        } else {
            Section(R.string.linked_devices) {
                for (device in linked) DeviceRow(device, isPrimary, confirm)
            }
        }
        if (!isPrimary) return@Page Text(stringResource(R.string.not_primary))
        invite?.let { SharedCode(it, isSecret = true) }
            ?: Button({ confirm { action { invite = it.createDeviceInvite() } } }) {
                Text(stringResource(R.string.add_device))
            }

        if (conversations?.isEmpty() != true || linked.isNotEmpty()) return@Page
        HorizontalDivider()
        Text(stringResource(R.string.link_explanation))
        ScanButton(R.string.scan_device, scan)
        SubmitField(R.string.paste_device, R.string.link) { core, code ->
            core.linkTo(code, Build.MODEL)
        }
    }
}

@Composable
private fun DeviceRow(
    device: Device,
    isManaged: Boolean,
    confirm: (() -> Unit) -> Unit,
) {
    val action = rememberAction()
    ListItem(
        supportingContent = {
            Column {
                if (!device.isConfirmed) Text(stringResource(R.string.confirm_device))
                SafetyDigits(device.safetyNumber)
                if (!device.isConfirmed) {
                    Button({ confirm { action { it.confirmDevice(device.id) } } }) {
                        Text(stringResource(R.string.numbers_match))
                    }
                }
            }
        },
        trailingContent = {
            if (!isManaged) return@ListItem
            LabelButton(R.string.remove) { action { it.removeDevice(device.id) } }
        },
        colors = rowColors(),
    ) {
        Text(device.name.ifBlank { stringResource(R.string.unnamed_device) })
    }
}

@Composable
fun ServersScreen(onBack: () -> Unit) {
    val action = rememberAction()
    val mailboxes by observe(emptyList()) { it.mailboxes() }
    val scan = rememberScanner { address -> action { it.addServer(address) } }

    Page(stringResource(R.string.servers), onBack) {
        Text(stringResource(R.string.servers_explanation))
        Rows {
            for (mailbox in mailboxes) MailboxRow(mailbox, mailboxes.size > 1)
        }
        Title(R.string.add_server)
        ScanButton(R.string.scan_server, scan)
        SubmitField(R.string.server_address, R.string.add) { core, address ->
            core.addServer(address)
        }
        Title(R.string.hidden_service)
        Text(stringResource(R.string.hidden_service_explanation))
        Button({ action { it.addHiddenService() } }) {
            Text(stringResource(R.string.add_hidden_service))
        }
    }
}

@Composable
private fun MailboxRow(mailbox: Mailbox, isRemovable: Boolean) {
    val action = rememberAction()
    val kind = if (mailbox.isOwn) R.string.hidden_service else R.string.server
    var isCodeOpen by remember { mutableStateOf(false) }
    ListItem(
        supportingContent = { Text(mailbox.address) },
        trailingContent = {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                if (!mailbox.isOwn) {
                    ActionIcon(Icons.Default.QrCode, R.string.code) {
                        isCodeOpen = !isCodeOpen
                    }
                }
                if (isRemovable) {
                    LabelButton(R.string.remove) {
                        action { it.removeMailbox(mailbox.address) }
                    }
                }
            }
        },
        colors = rowColors(),
    ) {
        Text(stringResource(kind))
    }
    if (!isCodeOpen) return
    Box(Modifier.padding(16.dp)) {
        SharedCode(mailbox.address, isSecret = false, isCopyable = false)
    }
}
