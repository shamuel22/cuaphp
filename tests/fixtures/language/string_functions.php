<?php
$a=[3,1,2]; sort($a); echo implode(",",$a),"\n"; $b=['b'=>2,'a'=>1]; ksort($b); print_r($b); usort($a,fn($x,$y)=>$y<=>$x); print_r($a);
var_dump(array_diff([1,2,3],[2]), array_sum([1,2.5]), round(2.5), round(-1234.567,2), 2**62, 3**39, 3**40, 2**-1, pow("3",2));
print_r(array_splice($a,1,1,['x','y'])); print_r($a);
var_dump(serialize([1,1.5,true,null,"a"=>['x'=>new ArrayObject2]]));
class ArrayObject2 { public $a=1; protected $b=[1]; private $c='z'; }
$o=unserialize(serialize(new ArrayObject2)); var_dump($o == new ArrayObject2, $o);
$x=[1]; $x[1]=&$x[0]; echo serialize($x),"\n"; $y=unserialize(serialize($x)); $y[0]=9; print_r($y);
printf("%05.2f|%-6s|%x|%'*10s|%e|%b\n",3.14159,"ab",255,"hi",12345.678,5);
echo ucwords("hello world"), ucfirst("abc"), wordwrap("The quick brown fox",10,"\n",true),"\n";
mt_srand(3); echo mt_rand(),",",mt_rand(1,100),",",rand(),"\n"; srand(5); print_r(array_rand([1,2,3,4,5],2)); $q=range(1,5); shuffle($q); print_r($q);
extract(['foo'=>1,'bar'=>2]); echo $foo+$bar,"\n"; print_r(compact('foo','bar'));
function f($p){ $z=1; print_r(get_defined_vars()); } f(3);
var_dump(is_callable('strlen'), is_callable('nope'), is_callable([new ArrayObject2,'q']), get_object_vars($o), get_class_methods('Exception'), class_parents(new InvalidArgumentException), class_implements('Exception'));
var_dump(round(5.055,2), round(5, -1), round(1.5, 0, RoundingMode::HalfEven), intdiv(7,2), fmod(7,3), base_convert('ff',16,2), array_multisort($q));
$arr=[1,2,3]; echo current($arr), next($arr), next($arr), key($arr); var_dump(next($arr)); reset($arr); end($arr); echo key($arr),"\n";
array_walk($arr, function(&$v,$k){$v=$v*2;}); print_r($arr);
print_r(array_map(null,[1,2],['a','b'])); echo htmlspecialchars("<a href='x'>&amp;"), html_entity_decode("&eacute;&lt;"), "\n";
print_r(str_split("abcdef",4)); print_r(sscanf("12 apples","%d %s")); echo similar_text("World","Word"), levenshtein("kitten","sitting"), soundex("Robert"),"\n";

foreach ([[0, false], [1, false], [1, true], [5, false], [5, true], [8, true], [-3, false]] as [$w, $cut])
    foreach (["The quick brown fox", "  two  spaces ", "aaaaaaaaaaaaaa b", "a--b--cccccccccc--", "", "x"] as $t)
        foreach (["\n", '--', ' '] as $b) echo json_encode(wordwrap($t, $w, $b, $cut)), ' ';
