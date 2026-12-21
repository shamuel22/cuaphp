<?php // values held by native code survive GC; callbacks and argument errors.
class O{public $v; public $me; function __construct($v){$this->v=$v;$this->me=$this;}}
$r=array_map(function($x){ gc_collect_cycles(); return new O($x); },[1,2,3]); gc_collect_cycles(); foreach($r as $o) echo $o->v; echo "\n";
echo implode(',',array_map(fn($o)=>$o->v,array_filter([new O(1),new O(2)],function($o){gc_collect_cycles();return $o->v>1;}))),"\n";
class G{ private $d=['a'=>1]; function __get($n){ gc_collect_cycles(); return $this->d[$n]??'none'; } function getIt(){ foreach([1,2] as $x){ yield $x=>$this->d; } } } $g=new G; echo $g->a,$g->zz,"\n"; foreach($g->getIt() as $k=>$v){ gc_collect_cycles(); echo $k,$v['a']; } echo "\n";
class It implements IteratorAggregate{ function getIterator():Iterator{ yield 'a'=>1; yield 'b'=>2; } } foreach(new It as $k=>$v) echo $k,$v; echo "\n";
class Bad implements IteratorAggregate{ function getIterator():Iterator{ throw new Exception('gi'); } } try{ foreach(new Bad as $x); }catch(Exception $e){ echo $e->getMessage(),"\n"; }
class Vis{ public $a=1; protected $b=2; private $c=3; function all(){ $s=''; foreach($this as $k=>$v) $s.=$k; return $s; } } $s=''; foreach(new Vis as $k=>$v) $s.=$k; echo $s,(new Vis)->all(),"\n";
class T{ private $n='t'; function f(){ return function(){ return $this->n; }; } static function mk(){ return static fn()=>static::class; } } class T2 extends T{} echo ((new T)->f())(),(T2::mk())(),"\n";
function &r(array &$a){ $a[]=1; return $a; } $z=[]; r($z); r($z); echo count($z),"\n";
function named(int $a,int $b=2,int ...$c){ return "$a-$b-".implode('|',$c); } echo named(b:5,a:1),named(1,2,3,4),"\n"; try{ named(1,2,3,"x"); }catch(TypeError $e){ echo $e->getMessage(),"\n"; } try{ named(1,a:2); }catch(Error $e){ echo $e->getMessage(),"\n"; } try{ named(1,q:2); }catch(TypeError $e){ echo $e->getMessage(),"\n"; } 
try{ call_user_func('nofn'); }catch(TypeError $e){ echo $e->getMessage(),"\n"; } echo call_user_func('strtoupper','abc'),implode(array_map('strlen',['a','bcd'])),"\n";
function dtor(){ $x=new class1; return 5; } class class1{function __destruct(){echo "dt";}} echo dtor(),"\n";
function thr(){ $x=new class1; throw new Exception("t"); } try{thr();}catch(Exception $e){ echo "|",$e->getMessage(),"\n"; $e=null; }
class DE{function __destruct(){ throw new Exception("de"); }} try{ $d=new DE; $d=null; }catch(Exception $e){ echo $e->getMessage(),"\n"; }
echo sprintf('%05d|%.2f|%5s|%%',42,3.14159,'ab'),number_format(1234567.891,2),"\n"; foreach(['%2147483648d','%99999999999999999999d'] as $f) try{ sprintf($f,1); echo "bad\n"; }catch(ValueError $e){ echo get_class($e),"\n"; } echo implode(',',range(PHP_INT_MAX-2,PHP_INT_MAX))," ",implode(',',range(5,1,2)),"\n";
