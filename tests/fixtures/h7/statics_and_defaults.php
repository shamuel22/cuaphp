<?php // static variables, shared static properties, array defaults.
function c(){ static $n=0; static $a=[]; $a[]=$n; return ++$n.count($a); } echo c(),c(),c(),"\n";
function l(){ static $x; $x.='a'; return $x; } l(); echo l(),"\n";
class M{ function f(){ static $k=10; return $k++; } static function g(){ static $z=['q'=>1]; $z['q']++; return $z['q']; } } class M2 extends M{}
echo (new M)->f(),(new M)->f(),M::g(),M::g(),(new M2)->f(),"\n";
$f=function(){ static $i=0; return ++$i; }; $h=$f; echo $f(),$f(),$h(),"\n";
function mk(){ return function(){ static $j=0; return ++$j; }; } $p=mk();$q=mk(); echo $p(),$p(),$q(),"\n";
class A{ public static $x=1; public static $arr=[1]; protected static $p=3; static function gp(){return static::$p;} } class B extends A{} class C2 extends A{ public static $x=100; }
B::$x=5; echo A::$x,C2::$x; A::$arr=[1,2]; echo count(B::$arr),B::gp(),"\n"; B::$x++; echo A::$x,"\n";
function d($a=[],$b=[1,'k'=>[2]]){ $a[]=1; return count($a).$b['k'][0]; } echo d(),d(),d([1,2]),"\n";
class Z{ public $items=[]; public array $m=['a'=>1]; const L=[1,2]; static $s=['z'=>[3]]; } $z=new Z; $y=new Z; $t=$z->items; $t[]=1; $z->items=$t; echo count($z->items),count($y->items),Z::L[1],Z::$s['z'][0],"\n";
