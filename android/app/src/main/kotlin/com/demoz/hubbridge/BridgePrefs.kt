package com.demoz.hubbridge

import android.annotation.SuppressLint
import android.content.Context

/** The user's choice, kept apart from whether the bridge runs right now. */
class BridgePrefs(context: Context) {
    private val prefs = context.getSharedPreferences("bridge", Context.MODE_PRIVATE)

    fun load(): Saved {
        val new = Saved()
        return Saved(on = prefs.getBoolean(KEY_ON, new.on), lan = prefs.getBoolean(KEY_LAN, new.lan))
    }

    /** Written at once: the process may be killed right after the user turned the bridge off. */
    @SuppressLint("ApplySharedPref")
    fun save(saved: Saved) {
        prefs.edit().putBoolean(KEY_ON, saved.on).putBoolean(KEY_LAN, saved.lan).commit()
    }

    private companion object {
        const val KEY_ON = "on"
        const val KEY_LAN = "lan"
    }
}
