rate=$(cat rate.txt) || exit 1
echo $(( $1 * rate / 100 ))
