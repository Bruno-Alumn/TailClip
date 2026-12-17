package io.github.brunoalumn.tailclip

import android.app.Application

class TailClipApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Notifications.createChannels(this)
    }
}
