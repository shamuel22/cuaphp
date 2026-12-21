<?php // class, interface, Closure, and relative types are enforced.
interface I{} class A implements I{} class B{} class A2 extends A{} enum E:string{case X='x';}
function a(A $a){return get_class($a);} function i(I $i){return 'i';} function c(Closure $c){return $c(3);} function cb(callable $c){return $c(4);}
function n(?A $a=null){return $a===null?'null':'obj';} function u(A|int $x){return is_int($x)?'int':'A';} function it(iterable $i){$s='';foreach($i as $x)$s.=$x;return $s;}
function o(object $o){return 'o';} function en(E $e){return $e->value;} function be(BackedEnum $e){return 'be';} function tr(Traversable $t){return 'tr';} function st(Stringable $t){return 'str';}
class S{function __toString(){return "S!";}}
echo a(new A2),i(new A),c(fn($x)=>$x*2),cb(fn($x)=>$x+1),n(),n(new A),u(5),u(new A),it([1,2]),it((function(){yield 7;})()),o(new B),en(E::X),be(E::X),tr((function(){yield 1;})()),st(new S),"\n";
foreach([fn()=>a(new B),fn()=>i(new B),fn()=>c("strlen"),fn()=>c(new B),fn()=>n(new B),fn()=>u("x"),fn()=>it(3),fn()=>o(3),fn()=>a(null),fn()=>cb("nofn_x y"),fn()=>st(new B),fn()=>be(new B)] as $f){ try{ $f(); echo "BAD\n"; }catch(TypeError $e){ echo $e->getMessage(),"\n"; } }
class R{ function f():A{ return new B; } function g():static{ return new R; } function h():int{ return "5"; } function v():void{} function m():self{return $this;} }
class R2 extends R{}
$r=new R2; try{$r->f();}catch(TypeError $e){echo $e->getMessage(),"\n";} try{$r->g();}catch(TypeError $e){echo $e->getMessage(),"\n";} var_dump($r->h()); var_dump($r->v()); echo get_class($r->m()),"\n";
class P{ public A $a; public ?int $n=null; public int $i=0; } $p=new P; try{$p->a=new B;}catch(TypeError $e){echo $e->getMessage(),"\n";} $p->i="12"; var_dump($p->i); try{$p->i="zz";}catch(TypeError $e){echo $e->getMessage(),"\n";}
