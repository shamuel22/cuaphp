<?php // exception codes, previous, and propagation through native callbacks.
$p=new LogicException("inner",7); $e=new RuntimeException("outer",42,$p); echo $e->getCode(),get_class($e->getPrevious()),$e->getPrevious()->getCode(),$e->getLine(),"\n";
$n=new Exception(code:3,message:'nm'); echo $n->getMessage(),$n->getCode(),"\n"; var_dump((new Exception)->getPrevious());
try{ array_map(function($x){ throw new DomainException("cb$x"); },[1,2]); }catch(LogicException $e){ echo $e->getMessage(),"\n"; }
class M{function __call($a,$b){throw new Exception("mc");} function __get($n){throw new Exception("mg");}} try{(new M)->z();}catch(Exception $e){echo $e->getMessage(),"\n";} try{(new M)->z;}catch(Exception $e){echo $e->getMessage(),"\n";}
function g(){ yield 1; throw new Exception("gen"); } try{ foreach(g() as $v) echo $v; }catch(Exception $e){ echo $e->getMessage(),"\n"; }
try{ usort2(); }catch(Exception $e){ echo $e->getMessage(),"\n"; } function usort2(){ try{ array_filter([1],function($x){ throw new Exception("af"); }); } finally { echo "fin\n"; } }
