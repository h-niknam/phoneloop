package dev.phoneloop.demoshop

import android.util.Log
import org.json.JSONObject
import java.util.Locale

/**
 * Checkout logic for the demo. The promo path has a deliberate bug, so PhoneLoop has a crash to
 * catch: for "SAVE10" the promo API answers 204 with no body, and the code assumes it never does.
 */
class CheckoutViewModel {

    data class PromoResponse(val code: String, val discountCents: Int)

    sealed interface PromoResult {
        data class Applied(val totalText: String) : PromoResult
        data object Invalid : PromoResult
    }

    private var totalCents = 2400

    fun applyPromo(code: String, done: (PromoResult) -> Unit) {
        val normalized = code.trim().uppercase(Locale.US)
        DemoApi.call("POST", "/cart/promo", """{"code":"$normalized"}""") { status, body ->
            if (status == 404) {
                done(PromoResult.Invalid)
                return@call
            }
            val response = parse(body)
            if (response == null) {
                Log.e("CheckoutVM", "promo response is null")
            }
            val discount = response!!.discountCents // NullPointerException: the bug PhoneLoop catches
            totalCents -= discount
            done(PromoResult.Applied(String.format(Locale.US, "$%d.%02d", totalCents / 100, totalCents % 100)))
        }
    }

    private fun parse(body: String?): PromoResponse? {
        val o = body?.let { JSONObject(it) } ?: return null
        return PromoResponse(o.optString("code"), o.optInt("discountCents"))
    }
}
