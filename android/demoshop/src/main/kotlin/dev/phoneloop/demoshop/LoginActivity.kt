package dev.phoneloop.demoshop

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.widget.Button

class LoginActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        title = getString(R.string.sign_in) // window title, read by PhoneLoop's "screen" events
        setContentView(R.layout.activity_login)
        findViewById<Button>(R.id.sign_in).setOnClickListener {
            DemoApi.call("POST", "/auth/login", """{"user":"sam"}""") { _, _ ->
                if (!isDestroyed) startActivity(Intent(this, CheckoutActivity::class.java))
            }
        }
    }
}
