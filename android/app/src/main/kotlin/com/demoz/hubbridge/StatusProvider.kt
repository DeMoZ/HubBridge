package com.demoz.hubbridge

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri

/**
 * Read-only state of the bridge for a computer, guarded by `android.permission.DUMP`. It
 * holds no secrets.
 *
 * `adb shell content query --uri content://com.demoz.hubbridge.status/state`
 */
class StatusProvider : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor {
        val saved = BridgePrefs(requireNotNull(context)).load()
        val running = BridgeService.isRunning
        // `error` is last: it is free text, and the computer reads the rest of the line.
        return MatrixCursor(arrayOf("on", "lan", "running", "port", "error")).apply {
            addRow(
                arrayOf<Any>(
                    saved.on.toString(),
                    (if (running) BridgeService.lanMode else saved.lan).toString(),
                    running.toString(),
                    if (running) BridgeService.port else BridgeService.PORT,
                    if (running) "" else BridgeService.lastError.replace('\n', ' '),
                )
            )
        }
    }

    // The permission does not guard this one: any app may ask, and gets no type, not a crash.
    override fun getType(uri: Uri): String? = null

    override fun insert(uri: Uri, values: ContentValues?): Uri? = throw UnsupportedOperationException()

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException()

    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException()
}
