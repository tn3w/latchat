package dev.tn3w.latchat

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.NotificationManager.IMPORTANCE_HIGH
import android.app.NotificationManager.IMPORTANCE_MIN
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import uniffi.latchat.CallState
import uniffi.latchat.CallStatus
import uniffi.latchat.NotificationDetail

const val CONNECTION_NOTIFICATION = 1
const val EXTRA_CONVERSATION = "conversation"
private const val CALL_NOTIFICATION = 2
private const val CONNECTION_CHANNEL = "connection"
private const val MESSAGE_CHANNEL = "messages"
private const val CALL_CHANNEL = "calls"

class Notifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        val channels = listOf(
            Triple(CONNECTION_CHANNEL, R.string.connection_channel, IMPORTANCE_MIN),
            Triple(MESSAGE_CHANNEL, R.string.message_channel, IMPORTANCE_HIGH),
            Triple(CALL_CHANNEL, R.string.call_channel, IMPORTANCE_HIGH),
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
        detail: NotificationDetail,
    ) {
        val isNamed = detail != NotificationDetail.NOTHING
        val public = builder(MESSAGE_CHANNEL)
            .setContentTitle(context.getString(R.string.new_message))
            .build()
        val notification = builder(MESSAGE_CHANNEL)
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

    fun showCall(status: CallStatus) {
        if (status.state != CallState.INCOMING) return manager.cancel(CALL_NOTIFICATION)

        val notification = builder(CALL_CHANNEL)
            .setContentTitle(context.getString(R.string.call_incoming))
            .setContentText(status.name)
            .setCategory(Notification.CATEGORY_CALL)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setFullScreenIntent(open(null), true)
            .setContentIntent(open(null))
            .setOngoing(true)
            .build()
        notification.flags = notification.flags or Notification.FLAG_INSISTENT
        manager.notify(CALL_NOTIFICATION, notification)
    }

    private fun builder(channel: String) = Notification.Builder(context, channel)
        .setSmallIcon(R.drawable.ic_notification)

    private fun open(conversation: Long?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
        conversation?.let { intent.putExtra(EXTRA_CONVERSATION, it) }
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return PendingIntent.getActivity(context, conversation.hashCode(), intent, flags)
    }
}
