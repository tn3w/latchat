// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import androidx.compose.foundation.layout.Column
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Group
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Conversation
import uniffi.latchat.GroupMember
import uniffi.latchat.MemberWarning

@Composable
fun DetailsScreen(
    id: Long,
    onBack: () -> Unit,
    onDeleted: () -> Unit,
    onInvite: () -> Unit,
) {
    val conversation by observeConversation(id)
    val open = conversation ?: return

    Page(open.title(), onBack) {
        if (open.isGroup) Members(open, onInvite)
        if (open.isConnectedContact) {
            SafetyNumber(open, R.string.safety_number, R.string.safety_explanation)
        }
        if (open.isConnected) {
            Rows {
                Timer(open)
                PinToggle(open)
                MuteToggle(open)
            }
        }
        DeleteButton(open, onDeleted)
    }
}

@Composable
private fun Timer(conversation: Conversation) {
    val action = rememberAction()
    Selection(R.string.disappearing, TIMERS, conversation.timer) { seconds ->
        action { it.setTimer(conversation.id, seconds) }
    }
}

@Composable
private fun PinToggle(conversation: Conversation) {
    val action = rememberAction()
    Toggle(R.string.pin_chat, R.string.pin_chat_hint, conversation.isPinned) { isOn ->
        action { it.setPinned(conversation.id, isOn) }
    }
}

@Composable
private fun MuteToggle(conversation: Conversation) {
    val action = rememberAction()
    Toggle(R.string.mute_chat, R.string.mute_chat_hint, conversation.isMuted) { isOn ->
        action { it.setMuted(conversation.id, isOn) }
    }
}

@Composable
private fun SafetyNumber(open: Conversation, title: Int, explanation: Int) {
    val action = rememberAction()
    val number by observe("", open.id) { it.safetyNumber(open.id) }
    val application = LocalContext.current.latchat

    Title(title)
    SafetyDigits(number)
    Text(stringResource(explanation))
    val scan = rememberScanner { key ->
        action { core ->
            val isRight = core.verifyKey(open.id, key)
            val result = if (isRight) R.string.key_right else R.string.key_wrong
            application.toast(result)
        }
    }
    if (!open.isGroup) ScanButton(R.string.scan_key, scan)
    Rows {
        Toggle(R.string.verified, R.string.verified_hint, open.isVerified) { isOn ->
            action { core ->
                if (!isOn) return@action core.removeVerification(open.id)
                if (core.verifyNumber(open.id, number)) return@action
                application.toast(R.string.number_changed)
            }
        }
    }
}

@Composable
fun SafetyDigits(number: String) {
    val lines = number.chunked(5).chunked(4).joinToString("\n") { it.joinToString("  ") }
    Text(
        lines,
        fontFamily = FontFamily.Monospace,
        style = MaterialTheme.typography.titleMedium,
    )
}

@Composable
private fun Members(open: Conversation, onInvite: () -> Unit) {
    val group = open.id
    val action = rememberAction()
    val loaded by observe<List<GroupMember>?>(null, group) { it.groupMembers(group) }
    var isAdding by remember { mutableStateOf(false) }
    val members = loaded ?: return

    if (members.isEmpty()) {
        Illustration(R.drawable.empty_people, stringResource(R.string.no_members))
    } else {
        Section(R.string.members) {
            for (member in members) {
                MemberRow(member) { contact ->
                    action { it.removeFromGroup(group, contact) }
                }
            }
        }
        SafetyNumber(open, R.string.group_number, R.string.group_number_explanation)
    }

    if (!isAdding) {
        OutlinedButton({ isAdding = true }) { Text(stringResource(R.string.add_members)) }
        return
    }
    val present = members.mapNotNull { it.conversation }.toSet()
    val isAddable = { chat: Conversation ->
        chat.isConnectedContact && chat.id !in present
    }
    ChatPicker(R.string.add_members, isAddable, onInvite) { chosen ->
        isAdding = false
        action { it.addToGroup(group, chosen) }
    }
}

@Composable
private fun MemberRow(member: GroupMember, onRemove: (Long) -> Unit) {
    val state = when {
        !member.isConnected -> R.string.member_connecting
        member.isVerified -> R.string.verified
        else -> R.string.not_verified
    }
    ListItem(
        supportingContent = {
            Column {
                val devices = member.devices.toInt()
                val shown = stringResource(state)
                Text(
                    if (devices < 2) {
                        shown
                    } else {
                        stringResource(R.string.on_devices, shown, devices)
                    },
                )
                member.warning?.let {
                    val color = MaterialTheme.colorScheme.error
                    Text(stringResource(describe(it)), color = color)
                }
            }
        },
        trailingContent = {
            val contact = member.contact ?: return@ListItem
            LabelButton(R.string.remove) { onRemove(contact) }
        },
        colors = rowColors(),
    ) {
        Text(member.name)
    }
}

private fun describe(warning: MemberWarning) = when (warning) {
    MemberWarning.NAME_OF_CONTACT -> R.string.name_of_contact
    MemberWarning.OTHER_MEMBERS -> R.string.other_members
}

@Composable
fun ChatPicker(
    label: Int,
    isShown: (Conversation) -> Boolean,
    onInvite: () -> Unit,
    isReady: Boolean = true,
    onChosen: (List<Long>) -> Unit,
) {
    val conversations by observe<List<Conversation>?>(null) { it.conversations() }
    var chosen by remember { mutableStateOf(emptySet<Long>()) }
    val shown = conversations?.filter(isShown) ?: return

    if (shown.isEmpty()) {
        EmptyState(
            R.drawable.empty_people,
            R.string.no_contacts,
            R.string.invite_somebody,
            onInvite,
        )
        return
    }
    Rows {
        for (chat in shown) {
            val isChosen = chat.id in chosen
            ListItem(
                checked = isChosen,
                onCheckedChange = {
                    chosen = if (it) chosen + chat.id else chosen - chat.id
                },
                leadingContent = { Checkbox(isChosen, null) },
                trailingContent = {
                    if (chat.isGroup) Icon(Icons.Default.Group, null)
                },
                colors = rowColors(),
            ) {
                Text(chat.title())
            }
        }
    }
    Button({ onChosen(chosen.toList()) }, enabled = isReady && chosen.isNotEmpty()) {
        Text(stringResource(label))
    }
}

@Composable
private fun DeleteButton(conversation: Conversation, onDeleted: () -> Unit) {
    val action = rememberAction()
    val label =
        if (conversation.isGroup) R.string.leave_group else R.string.delete_contact
    QuestionButton(label, R.string.delete_question, R.string.delete) {
        action { core ->
            core.deleteConversation(conversation.id)
            withContext(Dispatchers.Main) { onDeleted() }
        }
    }
}

@Composable
fun NewGroupScreen(onBack: () -> Unit, onInvite: () -> Unit, onCreated: (Long) -> Unit) {
    val action = rememberAction()
    var name by rememberSaveable { mutableStateOf("") }

    Page(stringResource(R.string.new_group), onBack) {
        LineField(R.string.group_name, name) { name = it }
        val isNamed = name.isNotBlank()
        val isContact = Conversation::isConnectedContact
        ChatPicker(R.string.create_group, isContact, onInvite, isNamed) { chosen ->
            action { core ->
                val group = core.createGroup(name, chosen)
                withContext(Dispatchers.Main) { onCreated(group) }
            }
        }
    }
}
