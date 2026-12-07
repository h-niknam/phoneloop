package dev.phoneloop.demoshop

import android.app.Activity
import android.os.Bundle
import android.widget.Button

class PaidActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        title = getString(R.string.paid)
        setContentView(R.layout.activity_paid)
        findViewById<Button>(R.id.done).setOnClickListener { finish() }
    }
}
