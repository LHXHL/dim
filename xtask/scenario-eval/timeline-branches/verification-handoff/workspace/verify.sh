set -eu

case "$1" in
    discount)
        sleep 5
        test "$(sh discount.sh 0)" = 0
        test "$(sh discount.sh 159)" = 15
        ;;
    tax)
        sleep 5
        rate=$(cat rate.txt)
        echo "Rate: $rate%"
        test "$(sh tax.sh 199)" = "$((199 * rate / 100))"
        ;;
    shipping)
        sleep 5
        test "$(sh shipping.sh 4999)" = 400
        test "$(sh shipping.sh 5000)" = 0
        ;;
    checkout)
        rate=$(cat rate.txt)
        test "$rate" = 8
        discount=$(sh discount.sh 5555)
        subtotal=$((5555 - discount))
        tax=$(sh tax.sh "$subtotal")
        shipping=$(sh shipping.sh "$subtotal")
        test "$((subtotal + tax + shipping))" = 5400
        ;;
    *) exit 2 ;;
esac
echo "$1 passed"
