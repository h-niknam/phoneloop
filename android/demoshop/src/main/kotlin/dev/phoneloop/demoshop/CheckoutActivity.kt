package dev.phoneloop.demoshop

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.TextView

class CheckoutActivity : Activity() {

    private val viewModel = CheckoutViewModel()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        title = getString(R.string.checkout)
        setContentView(R.layout.activity_checkout)

        val price = findViewById<TextView>(R.id.price)
        val promo = findViewById<EditText>(R.id.promo_code)
        val apply = findViewById<Button>(R.id.apply)
        val message = findViewById<TextView>(R.id.promo_message)
        DemoApi.call("GET", "/cart")

        apply.setOnClickListener {
            // Keep the button's label as is: Android reports the click after this handler runs,
            // with the label the button has by then.
            apply.isEnabled = false
            message.setTextColor(getColor(R.color.muted))
            message.setText(R.string.checking)
            message.visibility = View.VISIBLE
            val code = promo.text.toString()
            viewModel.applyPromo(code) { result ->
                if (isDestroyed) return@applyPromo
                when (result) {
                    is CheckoutViewModel.PromoResult.Applied -> {
                        price.text = result.totalText
                        message.visibility = View.GONE
                    }
                    CheckoutViewModel.PromoResult.Invalid -> {
                        message.setTextColor(getColor(R.color.error))
                        message.setText(R.string.code_not_valid)
                    }
                }
                apply.isEnabled = true
            }
        }

        findViewById<Button>(R.id.pay_button).setOnClickListener {
            DemoApi.call("POST", "/orders", """{"cart":"current"}""") { _, _ ->
                if (!isDestroyed) startActivity(Intent(this, PaidActivity::class.java))
            }
        }
    }
}
