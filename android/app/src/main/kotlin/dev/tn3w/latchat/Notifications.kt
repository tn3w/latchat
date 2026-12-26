// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

package dev.tn3w.latchat

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.NotificationManager.IMPORTANCE_HIGH
import android.app.NotificationManager.IMPORTANCE_LOW
import android.app.NotificationManager.IMPORTANCE_MIN
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.NotificationDetail
import uniffi.latchat.Settings

const val CONNECTION_NOTIFICATION = 1
const val EXTRA_CONVERSATION = "conversation"
const val EXTRA_TOKEN = "token"
private const val CALL_NOTIFICATION = 2
private const val CONNECTION_CHANNEL = "connection"
private const val MESSAGE_CHANNEL = "messages"
private const val CALL_CHANNEL = "calls"
private const val SILENT_CHANNEL = "silent"

class Notifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        val channels = listOf(
            Triple(CONNECTION_CHANNEL, R.string.connection_channel, IMPORTANCE_MIN),
            Triple(MESSAGE_CHANNEL, R.string.message_channel, IMPORTANCE_HIGH),
            Triple(CALL_CHANNEL, R.string.call_channel, IMPORTANCE_HIGH),
            Triple(SILENT_CHANNEL, R.string.silent_channel, IMPORTANCE_LOW),
        )
        for ((id, name, importance) in channels) {
            manager.createNotificationChannel(
                NotificationChannel(id, context.getString(name), importance),
            )
        }
    }

    fun connection(text: String): Notification = builder(CONNECTION_CHANNEL)
        .setContentTitle(text)
        .setContentIntent(open(null))
        .setOngoing(true)
        .build()

    fun showMessage(
        conversation: Long,
        sender: String,
        text: String,
        settings: Settings,
    ) {
        val detail = settings.notifications
        val channel = if (settings.lockdown) SILENT_CHANNEL else MESSAGE_CHANNEL
        val isNamed = detail != NotificationDetail.NOTHING
        val public = builder(channel)
            .setContentTitle(context.getString(R.string.new_message))
            .build()
        val notification = builder(channel)
            .setContentTitle(
                if (isNamed) sender else context.getString(R.string.new_message),
            )
            .setContentText(text.takeIf { detail == NotificationDetail.NAME_AND_TEXT })
            .setContentIntent(open(conversation))
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setPublicVersion(public)
            .setAutoCancel(true)
            .build()
        manager.notify("$conversation", 0, notification)
    }

    fun cancelMessages(conversation: Long) = manager.cancel("$conversation", 0)

    fun keepMessages(conversations: Set<Long>) {
        val kept = conversations.map { "$it" }
        manager.activeNotifications.filter { it.tag != null && it.tag !in kept }
            .forEach { manager.cancel(it.tag, it.id) }
    }

    fun hasMessages() = manager.activeNotifications.any { it.tag != null }

    fun showCall(status: CallStatus, settings: Settings) {
        if (status.state != CallState.INCOMING) return manager.cancel(CALL_NOTIFICATION)

        val isNamed = settings.notifications != NotificationDetail.NOTHING
        val channel = if (settings.lockdown) SILENT_CHANNEL else CALL_CHANNEL
        val notification = builder(channel)
            .setContentTitle(context.getString(R.string.call_incoming))
            .setContentText(status.name.takeIf { isNamed })
            .setCategory(Notification.CATEGORY_CALL)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setFullScreenIntent(open(null), true)
            .setContentIntent(open(null))
            .setOngoing(true)
            .build()
        if (!settings.lockdown) {
            notification.flags = notification.flags or Notification.FLAG_INSISTENT
        }
        manager.notify(CALL_NOTIFICATION, notification)
    }

    private fun builder(channel: String) = Notification.Builder(context, channel)
        .setSmallIcon(R.drawable.ic_notification)

    private fun open(conversation: Long?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
        conversation?.let { intent.putExtra(EXTRA_CONVERSATION, it) }
        intent.putExtra(EXTRA_TOKEN, context.latchat.intentToken)
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return PendingIntent.getActivity(context, conversation.hashCode(), intent, flags)
    }
}
