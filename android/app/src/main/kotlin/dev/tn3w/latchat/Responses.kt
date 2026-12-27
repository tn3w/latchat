// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.latchat.Conversation
import uniffi.latchat.PollResult
import uniffi.latchat.StoredMessage
import uniffi.latchat.availableReactions

private const val MAX_POLL_OPTIONS = 10

@Composable
fun Reactions(message: StoredMessage) {
    val action = rememberAction()
    FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        for (reaction in message.reactions) {
            val count = reaction.names.size + if (reaction.isOwn) 1 else 0
            FilterChip(
                selected = reaction.isOwn,
                onClick = {
                    val emoji = reaction.emoji.takeUnless { reaction.isOwn }
                    action { it.react(message.id, emoji) }
                },
                label = { Text("${reaction.emoji} $count") },
            )
        }
    }
}

@Composable
fun ReactionPicker(
    message: StoredMessage,
    onDraft: ((Draft) -> Unit)?,
    onForward: () -> Unit,
    onDismiss: () -> Unit,
) {
    val action = rememberAction()
    val own = message.reactions.find { it.isOwn }?.emoji
    val available = remember { availableReactions() }
    Question(
        onDismiss = onDismiss,
        title = R.string.react,
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                for (reaction in message.reactions) {
                    Text("${reaction.emoji}  ${names(reaction.names, reaction.isOwn)}")
                }
                FlowRow {
                    for (emoji in available) {
                        TextButton({
                            action { it.react(message.id, emoji.takeIf { it != own }) }
                            onDismiss()
                        }) {
                            Text(emoji, style = MaterialTheme.typography.headlineSmall)
                        }
                    }
                }
            }
        },
        answer = {
            val isForAll = message.isDeletableForAll
            val question = if (isForAll) R.string.delete_own else R.string.delete_received
            QuestionButton(R.string.delete, question, R.string.delete) {
                onDismiss()
                action { it.deleteMessage(message.id) }
            }
            if (onDraft == null) return@Question
            val isText = message.mime == null && message.poll == null
            if (isText && message.isFromThisDevice && !message.isForwarded) {
                LabelButton(R.string.edit) {
                    onDismiss()
                    onDraft(Draft(message.text, message.id, isEdit = true))
                }
            }
            if (message.poll == null) {
                LabelButton(R.string.forward) {
                    onDismiss()
                    onForward()
                }
            }
            LabelButton(R.string.reply) {
                onDismiss()
                onDraft(Draft(target = message.id))
            }
        },
    )
}

@Composable
private fun names(others: List<String>, isOwn: Boolean): String {
    val you = stringResource(R.string.you)
    return (listOf(you).filter { isOwn } + others).joinToString()
}

@Composable
fun PollOptions(message: Long, poll: PollResult) {
    val action = rememberAction()
    val chosen = poll.options.indices.filter { poll.options[it].isChosen }
    for ((index, option) in poll.options.withIndex()) {
        val change = { isOn: Boolean ->
            val kept = if (poll.allowsSeveral) chosen - index else emptyList()
            val votes = if (isOn) kept + index else kept
            action { it.vote(message, votes.map(Int::toUInt)) }
        }
        val role = if (poll.allowsSeveral) Role.Checkbox else Role.RadioButton
        Row(
            Modifier
                .fillMaxWidth()
                .toggleable(option.isChosen, role = role, onValueChange = change)
                .padding(vertical = 8.dp),
            Arrangement.spacedBy(8.dp),
            Alignment.CenterVertically,
        ) {
            if (poll.allowsSeveral) {
                Checkbox(option.isChosen, null)
            } else {
                RadioButton(option.isChosen, null)
            }
            Column(Modifier.weight(1f)) {
                Text(option.text)
                if (option.isChosen || option.voters.isNotEmpty()) {
                    Text(
                        names(option.voters, option.isChosen),
                        style = MaterialTheme.typography.labelMedium,
                    )
                }
            }
            Text("${option.voters.size + if (option.isChosen) 1 else 0}")
        }
    }
}

@Composable
fun NewPollScreen(group: Long, onBack: () -> Unit) {
    val action = rememberAction()
    var question by rememberSaveable { mutableStateOf("") }
    var options by rememberSaveable { mutableStateOf(listOf("", "")) }
    var allowsSeveral by rememberSaveable { mutableStateOf(false) }

    Page(stringResource(R.string.new_poll), onBack) {
        LineField(R.string.question, question) { question = it }
        for ((index, option) in options.withIndex()) {
            LineField(R.string.poll_option, option) { text ->
                val changed = options.toMutableList().also { it[index] = text }
                val needsMore =
                    changed.size < MAX_POLL_OPTIONS && changed.none { it.isBlank() }
                options = if (needsMore) changed + "" else changed
            }
        }
        Rows {
            val hint = R.string.several_answers_hint
            Toggle(R.string.several_answers, hint, allowsSeveral) { allowsSeveral = it }
        }
        val isComplete = question.isNotBlank() && options.count { it.isNotBlank() } >= 2
        Button({
            action { core ->
                core.sendPoll(group, question.trim(), options, allowsSeveral)
                withContext(Dispatchers.Main) { onBack() }
            }
        }, enabled = isComplete) {
            Text(stringResource(R.string.send))
        }
    }
}

@Composable
fun ForwardScreen(message: Long, onBack: () -> Unit, onInvite: () -> Unit) {
    val application = LocalContext.current.latchat
    val action = rememberAction()

    Page(stringResource(R.string.forward_to), onBack) {
        ChatPicker(R.string.forward, Conversation::isConnected, onInvite) { chosen ->
            onBack()
            action { core ->
                chosen.forEach { core.forward(message, it) }
                application.toast(R.string.forwarded)
            }
        }
    }
}
